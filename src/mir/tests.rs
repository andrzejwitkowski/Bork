use super::body::*;
use super::capability::Capability;
use super::print::print_body;
use super::verify::{verify, verify_with, VerifyError};
use crate::hir::Prim;
use crate::region_walk::RegionSite;
use crate::span::Span;
use crate::ty::{TyCtx, TyId};

mod fnonce;

struct Env {
    tcx: TyCtx,
    int: TyId,
    unit: TyId,
    handle: TyId,
    boolean: TyId,
}

fn env() -> Env {
    let mut tcx = TyCtx::new(&Default::default());
    let int = tcx.prim_id(Prim::I32);
    let unit = tcx.prim_id(Prim::Unit);
    let handle = tcx.arena_ref(int);
    let boolean = tcx.prim_id(Prim::Bool);
    Env { tcx, int, unit, handle, boolean }
}

fn stmt(kind: StmtKind) -> Statement {
    Statement { span: Span::default(), node: None, kind, debug: None, region: RegionId(0) }
}

fn term(kind: TermKind) -> Option<Terminator> {
    Some(Terminator { span: Span::default(), node: None, kind, region: RegionId(0) })
}

fn local(ty: TyId, kind: LocalKind) -> LocalDecl {
    LocalDecl { ty, kind, name: None, region: RegionId(0) }
}

fn p(n: u32) -> Place {
    Place::local(Local(n))
}

/// `_0: i32` (return), `_1: ArenaRef<i32>` temp, `_2`: region arena; one region `r0`; one block.
fn body(e: &Env, stmts: Vec<StmtKind>, t: TermKind) -> Body {
    Body {
        name: "f".into(),
        locals: vec![
            local(e.int, LocalKind::Return),
            local(e.handle, LocalKind::Temp),
            local(e.unit, LocalKind::Hidden(HiddenKind::RegionArena)),
        ],
        blocks: vec![Block { stmts: stmts.into_iter().map(stmt).collect(), term: term(t) }],
        regions: vec![RegionInfo { parent: None, site: RegionSite::Block, arena: 0 }],
        abi: CallAbi::default(),
        ret: Local(0),
        classes: Default::default(),
        env_modes: Vec::new(),
        openings: Vec::new(),
    }
}

fn ref_create(dst: u32) -> StmtKind {
    StmtKind::Ref(RefOp::Create {
        dst: p(dst),
        source: ArenaTarget::Current,
        target: ArenaTarget::Root,
        object: Operand::Const(Const::Int(0)), adaptive: false })
}

fn messages(e: &Env, b: &Body) -> Vec<String> {
    verify(b, &e.tcx).into_iter().map(|e| e.message).collect()
}

fn has(msgs: &[String], needle: &str) {
    assert!(msgs.iter().any(|m| m.contains(needle)), "expected `{needle}` in {msgs:?}");
}

#[test]
fn valid_body_with_region_and_consumed_ref_passes() {
    let e = env();
    let b = body(
        &e,
        vec![
            StmtKind::RegionEnter(RegionId(0)),
            ref_create(1),
            StmtKind::Ref(RefOp::Drop(Operand::Move(p(1)))),
            StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(7)))),
            StmtKind::RegionExit(RegionId(0)),
        ],
        TermKind::Return,
    );
    assert_eq!(messages(&e, &b), Vec::<String>::new());
}

#[test]
fn loop_with_reset_on_the_back_edge_passes() {
    let e = env();
    let mut b = body(&e, vec![StmtKind::RegionEnter(RegionId(0))], TermKind::Goto(BlockId(1)));
    b.blocks.push(Block {
        stmts: vec![stmt(StmtKind::RegionReset { region: RegionId(0), dst: Local(2) })],
        term: term(TermKind::Switch { value: Operand::Const(Const::Bool(true)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) }),
    });
    b.blocks.push(Block { stmts: vec![stmt(set(0, 0)), stmt(StmtKind::RegionExit(RegionId(0)))], term: term(TermKind::Return) });
    assert_eq!(messages(&e, &b), Vec::<String>::new());
}

#[test]
fn rejects_missing_terminator() {
    let e = env();
    let mut b = body(&e, vec![], TermKind::Return);
    b.blocks[0].term = None;
    has(&messages(&e, &b), "no terminator");
}

#[test]
fn rejects_jump_to_missing_block_and_missing_local() {
    let e = env();
    has(&messages(&e, &body(&e, vec![], TermKind::Goto(BlockId(9)))), "missing bb9");
    let b = body(&e, vec![StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(42))))], TermKind::Return);
    has(&messages(&e, &b), "missing local _42");
}

#[test]
fn rejects_unbalanced_regions() {
    let e = env();
    has(&messages(&e, &body(&e, vec![StmtKind::RegionEnter(RegionId(0))], TermKind::Return)), "leaves regions open");
    has(&messages(&e, &body(&e, vec![StmtKind::RegionExit(RegionId(0))], TermKind::Return)), "innermost open region");
}

#[test]
fn rejects_hidden_arena_without_abi() {
    let e = env();
    let b = body(
        &e,
        vec![StmtKind::Alloc { dst: p(0), kind: AllocKind::String, arena: ArenaTarget::ResultSink }],
        TermKind::Return,
    );
    has(&messages(&e, &b), "no result sink");
    let mut ok = b.clone();
    ok.abi.result_sink = true;
    assert_eq!(messages(&e, &ok), Vec::<String>::new());
}

#[test]
fn rejects_ref_temporary_consumed_twice_or_leaked() {
    let e = env();
    let twice = body(
        &e,
        vec![ref_create(1), StmtKind::Ref(RefOp::Drop(Operand::Move(p(1)))), StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))],
        TermKind::Return,
    );
    has(&messages(&e, &twice), "not live");
    has(&messages(&e, &body(&e, vec![ref_create(1)], TermKind::Return)), "unconsumed Ref temporaries");
}

/// The verifier's complaint when two paths reach a block with different open-region stacks (`walk_paths`).
fn is_region_mismatch(e: &VerifyError) -> bool {
    e.message.contains("paths reach this block with different open regions")
}

#[test]
fn rejects_branches_that_disagree_about_open_regions() {
    let e = env();
    let mut b = body(&e, vec![], TermKind::Switch { value: Operand::Const(Const::Bool(true)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) });
    b.blocks.push(Block { stmts: vec![stmt(StmtKind::RegionEnter(RegionId(0)))], term: term(TermKind::Goto(BlockId(3))) });
    b.blocks.push(Block { stmts: vec![], term: term(TermKind::Goto(BlockId(3))) });
    b.blocks.push(Block { stmts: vec![], term: term(TermKind::Unreachable) });
    has(&messages(&e, &b), "different open regions");
    // The filter the corpus test relies on recognises exactly this report, so a mismatch there cannot go unseen.
    assert!(verify(&b, &e.tcx).iter().any(is_region_mismatch));
}

#[test]
fn prints_a_stable_form() {
    let e = env();
    let b = body(
        &e,
        vec![StmtKind::RegionEnter(RegionId(0)), ref_create(1), StmtKind::Ref(RefOp::Drop(Operand::Move(p(1)))), StmtKind::RegionExit(RegionId(0))],
        TermKind::Return,
    );
    assert_eq!(
        print_body(&b, &e.tcx),
        "fn f (parent=false, sink=false) {\n  let _0: i32 [Return]\n  let _1: ArenaRef<i32> [Temp]\n  let _2: unit [Hidden(RegionArena)]\n  region r0 Block\n  bb0:\n    region_enter r0\n    _1 = ref_create source=current target=root 0\n    ref_drop move _1\n    region_exit r0\n    return\n}\n"
    );
}

#[test]
fn capability_ids_match_rfc_3_10() {
    let ids: Vec<_> = Capability::ALL.iter().map(|c| c.to_string()).collect();
    assert_eq!(
        ids,
        ["match-ref", "pat-presence", "move-escapes-arena", "capture-order-unknown", "borrowed-store-escapes", "field-access", "safe-field-enum", "indirect-call", "unit-elem", "unit-payload-bind", "object-equality", "unit-param", "unit-field", "main-signature"]
    );
}

#[test]
fn rejects_match_binding_to_missing_local() {
    let e = env();
    let arm = MirArm { pat: MirPat::Wildcard, bindings: vec![(Local(77), p(0))], target: BlockId(0) };
    let b = body(&e, vec![], TermKind::Match { scrutinee: p(0), arms: vec![arm] });
    has(&messages(&e, &b), "missing local _77");
}

/// `body` plus two `DebugScope` locals `_3`, `_4`.
fn scoped(e: &Env, stmts: Vec<StmtKind>, t: TermKind) -> Body {
    let mut b = body(e, stmts, t);
    b.locals.push(local(e.unit, LocalKind::Hidden(HiddenKind::DebugScope)));
    b.locals.push(local(e.unit, LocalKind::Hidden(HiddenKind::DebugScope)));
    b
}

#[test]
fn balanced_debug_scopes_pass() {
    let e = env();
    let b = scoped(&e, vec![set(0, 0), StmtKind::StorageLive(Local(3)), StmtKind::StorageLive(Local(4)), StmtKind::StorageDead(Local(4)), StmtKind::StorageDead(Local(3))], TermKind::Return);
    assert_eq!(messages(&e, &b), Vec::<String>::new());
}

#[test]
fn rejects_unbalanced_debug_scopes() {
    let e = env();
    has(&messages(&e, &scoped(&e, vec![StmtKind::StorageLive(Local(3))], TermKind::Return)), "leaves debug scopes live");
    has(&messages(&e, &scoped(&e, vec![StmtKind::StorageDead(Local(3))], TermKind::Return)), "innermost live debug scope");
    let crossed = scoped(&e, vec![StmtKind::StorageLive(Local(3)), StmtKind::StorageLive(Local(4)), StmtKind::StorageDead(Local(3))], TermKind::Return);
    has(&messages(&e, &crossed), "innermost live debug scope");
    has(&messages(&e, &scoped(&e, vec![StmtKind::StorageLive(Local(3)), StmtKind::StorageLive(Local(3))], TermKind::Return)), "already live");
    has(&messages(&e, &scoped(&e, vec![StmtKind::StorageLive(Local(1))], TermKind::Return)), "not a DebugScope");
}

#[test]
fn rejects_paths_that_disagree_about_live_debug_scopes() {
    let e = env();
    let mut b = scoped(&e, vec![], TermKind::Switch { value: Operand::Const(Const::Bool(true)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) });
    b.blocks.push(Block { stmts: vec![stmt(StmtKind::StorageLive(Local(3)))], term: term(TermKind::Goto(BlockId(3))) });
    b.blocks.push(Block { stmts: vec![], term: term(TermKind::Goto(BlockId(3))) });
    b.blocks.push(Block { stmts: vec![], term: term(TermKind::Abort(AbortReason::Bounds)) });
    has(&messages(&e, &b), "different live debug scopes");
    assert!(!messages(&e, &b).iter().any(|m| m.contains("regions")), "{:?}", messages(&e, &b));
}

#[test]
fn an_arena_must_exist_where_an_op_names_it() {
    let e = env();
    // `_0` is the `i32` return local: not a `Ref` temporary, so the allocation leaves nothing to consume.
    let alloc = |arena: ArenaTarget| vec![StmtKind::Alloc { dst: p(0), kind: AllocKind::String, arena }];
    // `r0` is not entered yet.
    has(&messages(&e, &body(&e, alloc(ArenaTarget::Region(RegionId(0))), TermKind::Return)), "not open here");
    // No open region and no caller parent: `current` names nothing.
    has(&messages(&e, &body(&e, alloc(ArenaTarget::Current), TermKind::Return)), "no open region and no caller parent");
    // The local is a plain temporary, not a dynamic arena.
    has(&messages(&e, &body(&e, alloc(ArenaTarget::Fresh(1)), TermKind::Return)), "not a DynamicArena");
    let mut with_parent = body(&e, [alloc(ArenaTarget::Current), vec![set(0, 0)]].concat(), TermKind::Return);
    with_parent.abi.caller_parent = true;
    assert_eq!(messages(&e, &with_parent), Vec::<String>::new());
    let open = body(&e, [vec![StmtKind::RegionEnter(RegionId(0))], alloc(ArenaTarget::Region(RegionId(0))), vec![set(0, 0), StmtKind::RegionExit(RegionId(0))]].concat(), TermKind::Return);
    assert_eq!(messages(&e, &open), Vec::<String>::new());
}

/// `_3: i32` and `_4: i32` plain temporaries on top of `body`.
fn with_ints(e: &Env, stmts: Vec<StmtKind>, t: TermKind) -> Body {
    let mut b = body(e, stmts, t);
    b.locals.push(local(e.int, LocalKind::Temp));
    b.locals.push(local(e.int, LocalKind::Temp));
    b
}

fn set(dst: u32, v: i64) -> StmtKind {
    StmtKind::Assign(p(dst), Rvalue::Use(Operand::Const(Const::Int(v))))
}

fn mv(dst: u32, src: u32) -> StmtKind {
    StmtKind::Assign(p(dst), Rvalue::Use(Operand::Move(p(src))))
}

fn cp(dst: u32, src: u32) -> StmtKind {
    StmtKind::Assign(p(dst), Rvalue::Use(Operand::Copy(p(src))))
}

#[test]
fn rejects_a_read_before_assignment_and_after_a_move() {
    let e = env();
    has(&messages(&e, &with_ints(&e, vec![cp(0, 3)], TermKind::Return)), "_3 is read before it was assigned");
    has(&messages(&e, &with_ints(&e, vec![set(3, 1), mv(4, 3), cp(0, 3)], TermKind::Return)), "_3 is read after it was moved");
    // Assigning again makes it readable.
    assert_eq!(messages(&e, &with_ints(&e, vec![set(3, 1), mv(4, 3), set(3, 2), cp(0, 3)], TermKind::Return)), Vec::<String>::new());
    // The return local must be assigned on every path.
    has(&messages(&e, &with_ints(&e, vec![], TermKind::Return)), "not assigned on every path");
}

/// bb0 branches to bb1 (runs `then`) or bb2 (nothing); both join at bb3, which runs `after`.
fn diamond(e: &Env, then: Vec<StmtKind>, after: Vec<StmtKind>) -> Body {
    let mut b = with_ints(e, vec![set(3, 1)], TermKind::Switch { value: Operand::Const(Const::Bool(true)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) });
    b.blocks.push(Block { stmts: then.into_iter().map(stmt).collect(), term: term(TermKind::Goto(BlockId(3))) });
    b.blocks.push(Block { stmts: vec![], term: term(TermKind::Goto(BlockId(3))) });
    b.blocks.push(Block { stmts: after.into_iter().map(stmt).collect(), term: term(TermKind::Return) });
    b
}

#[test]
fn a_conditional_move_is_only_an_error_when_read_afterwards() {
    let e = env();
    // Moved on one branch, never read again: fine.
    assert_eq!(messages(&e, &diamond(&e, vec![mv(4, 3)], vec![set(0, 0)])), Vec::<String>::new());
    // Moved on one branch, read after the join: maybe-moved.
    has(&messages(&e, &diamond(&e, vec![mv(4, 3)], vec![cp(0, 3)])), "_3 is read after it was moved");
    // Assigned on one branch only, read after the join: not definitely assigned.
    let mut b = diamond(&e, vec![set(4, 2)], vec![cp(0, 4)]);
    b.blocks[0].stmts.clear();
    has(&messages(&e, &b), "_4 is read before it was assigned");
}

#[test]
fn unreachable_blocks_are_not_analysed() {
    let e = env();
    let mut b = with_ints(&e, vec![set(0, 1)], TermKind::Return);
    b.blocks.push(Block { stmts: vec![stmt(cp(0, 3))], term: term(TermKind::Return) });
    assert_eq!(messages(&e, &b), Vec::<String>::new());
}

#[test]
fn a_store_into_a_projected_place_needs_its_base_and_index() {
    let e = env();
    let field = |base: u32| Place { local: Local(base), proj: vec![Proj::Field(0)] };
    let store = |dst: Place| StmtKind::Assign(dst, Rvalue::Use(Operand::Const(Const::Int(1))));
    // `_3` was never assigned.
    has(&messages(&e, &with_ints(&e, vec![store(field(3)), set(0, 0)], TermKind::Return)), "_3 is read before it was assigned");
    // Moved away first.
    has(&messages(&e, &with_ints(&e, vec![set(3, 1), mv(4, 3), store(field(3)), set(0, 0)], TermKind::Return)), "_3 is read after it was moved");
    // An uninitialised index local.
    let slot = Place { local: Local(3), proj: vec![Proj::Index(Box::new(Operand::Copy(p(4))))] };
    has(&messages(&e, &with_ints(&e, vec![set(3, 1), store(slot), set(0, 0)], TermKind::Return)), "_4 is read before it was assigned");
    // An assigned base is fine, and the store does not initialise it.
    assert_eq!(messages(&e, &with_ints(&e, vec![set(3, 1), store(field(3)), set(0, 0)], TermKind::Return)), Vec::<String>::new());
}

// --- lease ownership (RFC 0008 5.4, 5.5, 5.6; #412) ---

const R0: RegionId = RegionId(0);
const R1: RegionId = RegionId(1);
const R2: RegionId = RegionId(2);

/// `_1` Ref temp, `_2` scoped target arena, `_3` owner arena, `_4` Ref var in r1, `_5` observation, `_6` object,
/// `_7` absent flag, `_8` free dynamic arena. Regions: r0, and r1/r2 both inside r0.
fn lbody(e: &Env, blocks: Vec<Vec<(RegionId, StmtKind)>>, terms: Vec<TermKind>) -> Body {
    let arena = |_| local(e.unit, LocalKind::Hidden(HiddenKind::DynamicArena));
    let mut var = local(e.handle, LocalKind::Var);
    var.region = R1;
    let region = |parent| RegionInfo { parent, site: RegionSite::Block, arena: 0 };
    let mut blocks = blocks;
    blocks[0].splice(0..0, [(R0, StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0))))), (R0, StmtKind::Assign(p(4), Rvalue::Use(Operand::Const(Const::None))))]);
    Body {
        name: "f".into(),
        locals: vec![
            local(e.int, LocalKind::Return),
            local(e.handle, LocalKind::Temp),
            arena(0),
            arena(0),
            var,
            local(e.unit, LocalKind::Temp),
            local(e.int, LocalKind::Val),
            local(e.boolean, LocalKind::Temp),
            arena(0),
            local(e.unit, LocalKind::Hidden(HiddenKind::RegionArena)),
        ],
        blocks: blocks
            .into_iter()
            .zip(terms)
            .map(|(b, t)| Block { stmts: b.into_iter().map(|(region, kind)| Statement { region, ..stmt(kind) }).collect(), term: term(t) })
            .collect(),
        regions: vec![region(None), region(Some(R0)), region(Some(R0))],
        abi: CallAbi::default(),
        ret: Local(0),
        classes: Default::default(),
        env_modes: Vec::new(),
        openings: Vec::new(),
    }
}

fn one(steps: Vec<(RegionId, StmtKind)>) -> Body {
    lbody(&env(), vec![steps], vec![TermKind::Return])
}

fn lease_end() -> (RegionId, StmtKind) {
    (R0, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1)))))
}

fn create_scoped(parent: ArenaTarget) -> StmtKind {
    StmtKind::ArenaCreateDynamic { dst: Local(2), parent, scoped: true }
}

fn root_into(owner: ArenaTarget) -> StmtKind {
    StmtKind::RegisterStrongRoot { owner, arena: Local(2) }
}

fn lmsgs(b: &Body) -> Vec<String> {
    messages(&env(), b)
}

/// The lease analysis alone: some fixtures read through places whose type the verifier cannot resolve (it rejects those
/// for `Clone`), to check that the analysis treats an untracked source as unknown.
fn lease_only(b: &Body) -> Vec<String> {
    super::lease::check(b, &env().tcx, &super::Summaries::default()).expect("certified").into_iter().map(|(_, _, m)| m).collect()
}

fn assert_clean(b: &Body) {
    assert_eq!(lmsgs(b), Vec::<String>::new());
}

/// Enters r0 then r1, makes the target scoped in `parent`, registers a lease owned by `owner`.
fn conf(parent: ArenaTarget, owner: ArenaTarget) -> Body {
    one(vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(parent)),
        (R1, root_into(owner)),
        (R1, StmtKind::RegionExit(R1)),
        (R0, StmtKind::RegionExit(R0)),
    ])
}

#[test]
fn conf_is_relative_to_the_parent_of_the_target() {
    // Same parent and a lexical descendant of the parent are in Scope(parent).
    assert_clean(&conf(ArenaTarget::Current, ArenaTarget::Current));
    assert_clean(&conf(ArenaTarget::Region(R0), ArenaTarget::Current));
    assert_clean(&conf(ArenaTarget::Region(R0), ArenaTarget::Region(R1)));
    // An outer lexical owner is not: it can end after the parent of the target.
    has(&lmsgs(&conf(ArenaTarget::Current, ArenaTarget::Region(R0))), "Conf:");
    // Neither is a free dynamic arena, the root, or an owner whose arena is not proven.
    has(&lmsgs(&conf(ArenaTarget::Current, ArenaTarget::Fresh(8))), "Conf:");
    has(&lmsgs(&conf(ArenaTarget::Current, ArenaTarget::Root)), "Conf:");
    has(&lmsgs(&conf(ArenaTarget::Current, ArenaTarget::Home(Local(4)))), "Conf:");
}

#[test]
fn conf_rejects_an_unrelated_lexical_region_and_incompatible_scoped_owners() {
    let sibling = one(vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(ArenaTarget::Current)),
        (R1, StmtKind::RegionExit(R1)),
        (R0, StmtKind::RegionEnter(R2)),
        (R2, root_into(ArenaTarget::Current)),
        (R2, StmtKind::RegionExit(R2)),
        (R0, StmtKind::RegionExit(R0)),
    ]);
    // `RegisterStrongRoot` registers a counted lease whatever the creation order: a newer sibling region is no exemption.
    has(&lmsgs(&sibling), "Conf:");
    // The same owner entered *before* the target is `Strong`, counted, and outside Scope(r1).
    let older_owner = one(vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::ArenaCreateDynamic { dst: Local(3), parent: ArenaTarget::Current, scoped: true }),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(ArenaTarget::Current)),
        (R1, root_into(ArenaTarget::Fresh(3))),
        (R1, StmtKind::RegionExit(R1)),
        (R0, StmtKind::RegionExit(R0)),
    ]);
    has(&lmsgs(&older_owner), "Conf:");
    // A scoped owner is in Scope(L) only when its own parent is inside L.
    let scoped_owner = |owner_parent: ArenaTarget, target_parent: ArenaTarget| {
        one(vec![
            (R0, StmtKind::RegionEnter(R0)),
            (R0, StmtKind::RegionEnter(R1)),
            (R1, StmtKind::ArenaCreateDynamic { dst: Local(3), parent: owner_parent, scoped: true }),
            (R1, create_scoped(target_parent)),
            (R1, root_into(ArenaTarget::Fresh(3))),
            (R1, StmtKind::RegionExit(R1)),
            (R0, StmtKind::RegionExit(R0)),
        ])
    };
    assert_clean(&scoped_owner(ArenaTarget::Current, ArenaTarget::Current));
    assert_clean(&scoped_owner(ArenaTarget::Current, ArenaTarget::Region(R0)));
    has(&lmsgs(&scoped_owner(ArenaTarget::Region(R0), ArenaTarget::Current)), "Conf:");
}

/// A Ref temp `_1` whose target is the scoped arena (parent r1), still live where `end` runs; `consume` drops it first.
fn live_temp(end: StmtKind, consume: bool) -> Body {
    let mut v = vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(ArenaTarget::Current)),
        (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Current, target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false })),
    ];
    if consume {
        v.push((R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))));
    }
    v.extend([(R1, end), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
    if !consume {
        v.push(lease_end());
    }
    one(v)
}

#[test]
fn a_temporary_into_a_scoped_arena_cannot_outlive_the_parent_or_survive_a_reset() {
    // A reset of r1 clears the arena of the parent while the temporary still targets a child of it.
    has(&lmsgs(&live_temp(StmtKind::RegionReset { region: R1, dst: Local(9) }, false)), "lexical parent");
    // Ending r1 does the same.
    has(&lmsgs(&live_temp(StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(1)))), false)), "lexical parent");
}

#[test]
fn a_temporary_consumed_before_the_region_ends_is_fine_and_a_branch_that_keeps_it_is_not() {
    assert_clean(&live_temp(StmtKind::RegionReset { region: R1, dst: Local(9) }, true));
    // One branch consumes it, the other keeps it past the end of r1.
    let b = lbody(
        &env(),
        vec![
            vec![
                (R0, StmtKind::RegionEnter(R0)),
                (R0, StmtKind::RegionEnter(R1)),
                (R1, create_scoped(ArenaTarget::Current)),
                (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Current, target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false })),
            ],
            vec![(R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1)))))],
            vec![],
            vec![(R1, StmtKind::RegionExit(R1)), (R0, StmtKind::RegionExit(R0))],
        ],
        vec![
            TermKind::Switch { value: Operand::Const(Const::Bool(true)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) },
            TermKind::Goto(BlockId(3)),
            TermKind::Goto(BlockId(3)),
            TermKind::Return,
        ],
    );
    let m = lmsgs(&b);
    assert!(m.iter().any(|m| m.contains("lexical parent") || m.contains("different live Ref temporaries")), "{m:?}");
}

fn exit_r1() -> StmtKind {
    StmtKind::RegionExit(R1)
}

#[test]
fn a_clone_carries_the_owner_it_was_cloned_from() {
    // `_4` lives in r1; its same-owner clone is uncounted for `Arena`/`Borrow` kinds, so it must not outlive r1.
    let clone = StmtKind::Ref(RefOp::Clone { dst: p(1), src: Operand::Copy(p(4)) });
    let leak = one(vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), (R1, clone.clone()), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0)), lease_end()]);
    has(&lmsgs(&leak), "whose kind it carries");
    let kept = one(vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, clone),
        (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))),
        (R1, exit_r1()),
        (R0, StmtKind::RegionExit(R0)),
    ]);
    assert_clean(&kept);
}

/// `Observe` of `_1` (target: the scoped arena, parent r1), switch on the flag, `then` on the present path.
fn observed(then: Vec<(RegionId, StmtKind)>, flag_redefined: bool) -> Body {
    let mut head = vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(ArenaTarget::Current)),
        (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Current, target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false })),
        (R1, StmtKind::Observe { obs: Local(5), object: Local(6), absent: Local(7), value: Operand::Copy(p(1)) }),
        (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))),
    ];
    if flag_redefined {
        head.push((R1, StmtKind::Assign(p(7), Rvalue::Use(Operand::Const(Const::Bool(false))))));
    }
    let tail = vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))];
    lbody(
        &env(),
        vec![head, then, tail],
        vec![TermKind::Switch { value: Operand::Copy(p(7)), cases: vec![(1, BlockId(2))], otherwise: BlockId(1) }, TermKind::Goto(BlockId(2)), TermKind::Return],
    )
}

fn register(arena: ArenaTarget) -> (RegionId, StmtKind) {
    (R1, StmtKind::ObservationRegister { arena, obs: Local(5) })
}

#[test]
fn an_observation_registers_where_it_is_cleaned_up_and_that_must_be_inside_the_target_scope() {
    assert_clean(&observed(vec![register(ArenaTarget::Current)], false));
    assert_clean(&observed(vec![(R1, StmtKind::ObservationRelease(Local(5)))], false));
    // Registration into an outer region or the root is not cleanup in r1: the pin outlives the target's parent.
    has(&lmsgs(&observed(vec![register(ArenaTarget::Region(R0))], false)), "Conf:");
    has(&lmsgs(&observed(vec![register(ArenaTarget::Root)], false)), "Conf:");
    // Never converted into a release: no registration and no release leaves the pin held.
    has(&lmsgs(&observed(vec![], false)), "outlives");
    // A second explicit release.
    has(&lmsgs(&observed(vec![(R1, StmtKind::ObservationRelease(Local(5))), (R1, StmtKind::ObservationRelease(Local(5)))], false)), "released twice");
}

#[test]
fn an_overwritten_absent_flag_no_longer_proves_the_pin() {
    // The flag is reassigned after `Observe`, so the switch says nothing about the pin: the present path may hold none.
    let b = observed(vec![register(ArenaTarget::Current)], true);
    has(&lmsgs(&b), "without a pin on every path");
}

#[test]
fn a_path_that_never_took_the_observation_is_not_a_path_that_holds_its_pin() {
    let b = lbody(
        &env(),
        vec![
            vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1))],
            vec![
                (R1, create_scoped(ArenaTarget::Current)),
                (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Current, target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false })),
                (R1, StmtKind::Observe { obs: Local(5), object: Local(6), absent: Local(7), value: Operand::Copy(p(1)) }),
                (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))),
            ],
            vec![],
            vec![(R1, StmtKind::ObservationRelease(Local(5))), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))],
        ],
        vec![
            TermKind::Switch { value: Operand::Const(Const::Bool(true)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) },
            TermKind::Goto(BlockId(3)),
            TermKind::Goto(BlockId(3)),
            TermKind::Return,
        ],
    );
    has(&lmsgs(&b), "no pin on every path");
}

#[test]
fn a_registered_ref_slot_is_written_only_by_store() {
    let reg = (R1, StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: p(4), glue: DropGlue::RefSlot });
    let with = |write: StmtKind| one(vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), reg.clone(), (R1, write), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
    let store = StmtKind::Ref(RefOp::Store { slot: p(4), owner: ArenaTarget::Current, value: Operand::Const(Const::None), fresh: false, adaptive: false });
    assert_clean(&with(store));
    has(&lmsgs(&with(StmtKind::Assign(p(4), Rvalue::Use(Operand::Const(Const::None))))), "only `Store` may write it");
}

#[test]
fn a_closure_environment_owns_a_counted_lease_only_when_its_arena_is_older_than_the_target() {
    let capture = |free_first: bool| {
        let free = (R0, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Root, scoped: false });
        let target = vec![
            (R0, StmtKind::RegionEnter(R1)),
            (R1, create_scoped(ArenaTarget::Current)),
            (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Current, target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false })),
        ];
        let closure = (R1, StmtKind::Assign(p(6), Rvalue::Closure { function: "f".into(), captures: vec![Operand::Move(p(1))], modes: vec![crate::hir::CaptureMode::InPlace], owned_refs: vec![true], arena: ArenaTarget::Fresh(8) }));
        let mut v = vec![(R0, StmtKind::RegionEnter(R0))];
        if free_first {
            v.push(free.clone());
        }
        v.extend(target);
        if !free_first {
            v.push((R1, free.1.clone()));
        }
        v.extend([closure, (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
        one(v)
    };
    // Free arena first: `Strong`, counted, DynamicFree -> DynamicScoped.
    has(&lmsgs(&capture(true)), "Conf: closure capture");
    // Free arena after the target: `Weak`, not counted (the `closure_field_ref_outer_block` program).
    assert_clean(&capture(false));
}

#[test]
fn a_ref_into_a_scoped_arena_does_not_leave_the_body_by_call_or_return() {
    let head = || {
        vec![
            (R0, StmtKind::RegionEnter(R0)),
            (R0, StmtKind::RegionEnter(R1)),
            (R1, create_scoped(ArenaTarget::Current)),
            (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Current, target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false })),
        ]
    };
    let call = lbody(
        &env(),
        vec![[head(), vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]].concat(), vec![]],
        vec![TermKind::Call { callee: "g".into(), args: vec![Operand::Move(p(1))], hidden: vec![], dest: p(0), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }, TermKind::Return],
    );
    has(&lmsgs(&call), "passed to a call");
    let mut ret = lbody(&env(), vec![[head(), vec![(R1, StmtKind::Assign(p(0), Rvalue::Use(Operand::Move(p(1))))), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]].concat()], vec![TermKind::Return]);
    ret.locals[0].ty = env().handle;
    has(&lmsgs(&ret), "returned");
}

#[test]
fn an_observation_of_a_ref_read_from_a_field_may_target_any_scoped_arena() {
    let field = Place { local: Local(4), proj: vec![Proj::Field(0)] };
    let body = |arena: ArenaTarget| {
        lbody(
            &env(),
            vec![
                vec![
                    (R0, StmtKind::RegionEnter(R0)),
                    (R0, StmtKind::RegionEnter(R1)),
                    (R1, create_scoped(ArenaTarget::Current)),
                    (R1, StmtKind::Ref(RefOp::Clone { dst: p(1), src: Operand::Copy(field.clone()) })),
                    (R1, StmtKind::Observe { obs: Local(5), object: Local(6), absent: Local(7), value: Operand::Copy(p(1)) }),
                    (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))),
                ],
                vec![(R1, StmtKind::ObservationRegister { arena, obs: Local(5) })],
                vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))],
            ],
            vec![TermKind::Switch { value: Operand::Copy(p(7)), cases: vec![(1, BlockId(2))], otherwise: BlockId(1) }, TermKind::Goto(BlockId(2)), TermKind::Return],
        )
    };
    assert_eq!(lease_only(&body(ArenaTarget::Current)), Vec::<String>::new());
    has(&lease_only(&body(ArenaTarget::Region(R0))), "Conf: observation");
}

// --- may-provenance, creation order, Store and Clone (RFC 0008 5.2, 5.4, 5.5; #412) ---

/// `Create` into `dst` (`_1`) with the given target arena local.
fn create_into(dst: u32, target: u32) -> (RegionId, StmtKind) {
    (R1, StmtKind::Ref(RefOp::Create { dst: p(dst), source: ArenaTarget::Current, target: ArenaTarget::Fresh(target), object: Operand::Const(Const::Int(0)), adaptive: false }))
}

fn call_with(arg: u32) -> TermKind {
    TermKind::Call { callee: "g".into(), args: vec![Operand::Move(p(arg))], hidden: vec![], dest: p(0), target: Some(BlockId(4)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }
}

/// Two branches make `_1` point into different scoped arenas (`_2` and `_8`); `merge` runs after the join.
fn two_targets(merge: Vec<(RegionId, StmtKind)>, term: TermKind) -> Body {
    let keep = merge.is_empty() && matches!(term, TermKind::Goto(_));
    let head = vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(ArenaTarget::Current)),
        (R1, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Current, scoped: true }),
    ];
    lbody(
        &env(),
        vec![head, vec![create_into(1, 2)], vec![create_into(1, 8)], merge, [vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))], if keep { vec![lease_end()] } else { vec![] }].concat()],
        vec![
            TermKind::Switch { value: Operand::Const(Const::Bool(true)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) },
            TermKind::Goto(BlockId(3)),
            TermKind::Goto(BlockId(3)),
            term,
            TermKind::Return,
        ],
    )
}

#[test]
fn a_ref_merged_from_branches_keeps_every_scoped_target() {
    // After the join `_1` may point into `_2` or `_8`; neither the merge nor the escape may forget one of them.
    has(&lmsgs(&two_targets(vec![], call_with(1))), "passed to a call");
    // Still live where r1 ends: the union has a target whose parent is r1.
    let m = lmsgs(&two_targets(vec![], TermKind::Goto(BlockId(4))));
    assert!(m.iter().any(|m| m.contains("lexical parent") || m.contains("different live Ref temporaries")), "{m:?}");
    // Observed after the join, then left pinned past r1.
    let observe = vec![(R1, StmtKind::Observe { obs: Local(5), object: Local(6), absent: Local(7), value: Operand::Copy(p(1)) }), (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1)))))];
    let m = lmsgs(&two_targets(observe, TermKind::Goto(BlockId(4))));
    assert!(m.iter().any(|m| m.contains("outlives")), "{m:?}");
}

#[test]
fn a_ref_of_unknown_provenance_is_treated_as_possibly_scoped() {
    // `_1` is cloned out of a field of an argument object: its target is not tracked, so it may be any scoped arena.
    let field = Place { local: Local(4), proj: vec![Proj::Field(0), Proj::Field(1)] };
    let b = lbody(
        &env(),
        vec![
            vec![
                (R0, StmtKind::RegionEnter(R0)),
                (R0, StmtKind::RegionEnter(R1)),
                (R1, create_scoped(ArenaTarget::Current)),
                (R1, StmtKind::Ref(RefOp::Clone { dst: p(1), src: Operand::Copy(field) })),
            ],
            vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))],
        ],
        vec![TermKind::Call { callee: "g".into(), args: vec![Operand::Move(p(1))], hidden: vec![], dest: p(0), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }, TermKind::Return],
    );
    has(&lease_only(&b), "passed to a call");
}

#[test]
fn a_store_keeps_the_scoped_target_of_the_stored_ref() {
    // `_4` receives a Ref into the scoped arena by `Store`; a clone of `_4` that is passed on must still be rejected.
    let store = StmtKind::Ref(RefOp::Store { slot: p(4), owner: ArenaTarget::Current, value: Operand::Move(p(1)), fresh: false, adaptive: false });
    let b = lbody(
        &env(),
        vec![
            vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), (R1, create_scoped(ArenaTarget::Current)), create_into(1, 2), (R1, store), (R1, StmtKind::Ref(RefOp::Clone { dst: p(1), src: Operand::Copy(p(4)) }))],
            vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))],
        ],
        vec![call_with_next(1), TermKind::Return],
    );
    has(&lmsgs(&b), "passed to a call");
}

fn call_with_next(arg: u32) -> TermKind {
    TermKind::Call { callee: "g".into(), args: vec![Operand::Move(p(arg))], hidden: vec![], dest: p(0), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }
}

#[test]
fn register_strong_root_is_counted_whatever_the_creation_order() {
    // L0: a scoped arena holding a lease on itself.
    let b = one(vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), (R1, create_scoped(ArenaTarget::Current)), (R1, root_into(ArenaTarget::Fresh(2))), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
    has(&lmsgs(&b), "L0");
    // I1: a scoped owner created after its target cannot hold the counted lease.
    let newer = one(vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(ArenaTarget::Current)),
        (R1, StmtKind::ArenaCreateDynamic { dst: Local(3), parent: ArenaTarget::Current, scoped: true }),
        (R1, root_into(ArenaTarget::Fresh(3))),
        (R1, exit_r1()),
        (R0, StmtKind::RegionExit(R0)),
    ]);
    has(&lmsgs(&newer), "I1");
}

/// The closure capture of the `Weak` exemption test, in a loop (order proven for the current instances) or with its region entered again.
fn capture_loop(reenter: bool) -> Body {
    let free = (R1, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Root, scoped: false });
    let closure = (R1, StmtKind::Assign(p(0), Rvalue::Closure { function: "f".into(), captures: vec![Operand::Move(p(1))], modes: vec![crate::hir::CaptureMode::InPlace], owned_refs: vec![true], arena: ArenaTarget::Fresh(8) }));
    let body = vec![(R1, create_scoped(ArenaTarget::Current)), create_into(1, 2), free, closure];
    if reenter {
        // r1 is left and entered again, so every arena of the first pass is gone and `_2` is a new instance.
        let mut v = vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1))];
        v.extend([(R1, create_scoped(ArenaTarget::Current)), (R1, exit_r1()), (R0, StmtKind::RegionEnter(R1))]);
        v.extend(body);
        v.extend([(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
        return one(v);
    }
    lbody(
        &env(),
        vec![vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1))], body, vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]],
        vec![TermKind::Goto(BlockId(1)), TermKind::Switch { value: Operand::Const(Const::Bool(true)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) }, TermKind::Return],
    )
}

#[test]
fn creation_order_is_proven_again_for_the_current_instances_of_a_loop() {
    // Both arenas are made again on every iteration, in the same order: the exemption holds for the instances in use.
    let m = lmsgs(&capture_loop(false));
    assert!(!m.iter().any(|m| m.contains("Conf: closure capture")), "{m:?}");
}

#[test]
fn an_age_proof_does_not_survive_the_same_arena_being_created_again_without_leaving_its_region() {
    // Target, then free owner, then the target again in the same region: the owner is older than the new target.
    let target = (R1, create_scoped(ArenaTarget::Current));
    let free = (R0, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Root, scoped: false });
    let lease = (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Fresh(8), target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false }));
    let drop = (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1)))));
    let steps = |again: bool| {
        let mut v = vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), target.clone(), free.clone()];
        if again {
            v.push(target.clone());
        }
        v.extend([lease.clone(), drop.clone(), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
        one(v)
    };
    let once = lmsgs(&steps(false));
    assert!(!once.iter().any(|m| m.contains("Conf: Create")), "{once:?}");
    has(&lmsgs(&steps(true)), "Conf: Create");
}

/// `_10` is a text value allocated in the free arena `_8`, then a `Create` owned by `ObjectArena(_10)` into the scoped `_2`.
/// `_8` is made once before `_2` and again after it; `_10` is allocated before the second `_8` when `stale`. Returns the
/// `Conf` messages of the run.
fn object_owner(stale: bool) -> Vec<String> {
    let mut e = env();
    let text = e.tcx.string(false);
    let free = (R1, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Root, scoped: false });
    let alloc = (R1, StmtKind::Alloc { dst: p(10), kind: AllocKind::String, arena: ArenaTarget::Fresh(8) });
    let lease = (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::ObjectArena(Local(10)), target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false }));
    let mut v = vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), free.clone(), (R1, create_scoped(ArenaTarget::Current))];
    v.extend(if stale { [alloc, free] } else { [free, alloc] });
    v.extend([lease, (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
    let mut b = lbody(&e, vec![v], vec![TermKind::Return]);
    b.locals.push(local(text, LocalKind::Val));
    messages(&e, &b).into_iter().filter(|m| m.contains("Conf:")).collect()
}

#[test]
fn an_owner_read_from_an_earlier_instance_does_not_use_the_order_of_the_current_one() {
    // The object lives in the first `_8`, which is older than `_2`: the lease is counted and `_8` is outside the scope of
    // `_2`'s parent. The current `_8` is younger than `_2` and would make it a Weak lease.
    has(&object_owner(true), "Conf: Create");
    assert_eq!(object_owner(false), Vec::<String>::new());
}

/// `Rehome` of `value` into the free arena `_8` (made after the scoped `_2`, so `_8` is the younger arena: a Weak lease).
/// `stale_ref`: `_1` points into the first `_2`, which is created again before `_8`. `_1` is the only `Ref` operand.
fn rehome_after(stale_ref: bool) -> Vec<String> {
    let free = (R1, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Root, scoped: false });
    let rehome = (R1, StmtKind::Ref(RefOp::Rehome { dst: p(1), owner: ArenaTarget::Fresh(8), value: Operand::Move(p(1)), adaptive: false, keep: false }));
    let mut v = vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), (R1, create_scoped(ArenaTarget::Current))];
    if stale_ref {
        v.extend([create_into(1, 2), (R1, create_scoped(ArenaTarget::Current)), free, rehome]);
    } else {
        v.extend([(R1, create_scoped(ArenaTarget::Current)), free, create_into(1, 2), rehome]);
    }
    v.extend([(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
    lease_only(&one(v)).into_iter().filter(|m| m.contains("Conf:")).collect()
}

#[test]
fn a_target_read_from_an_earlier_instance_does_not_use_the_order_of_the_current_one() {
    // `_1` names the first `_2`, whose arena is gone: only the later `_2` is older than `_8`.
    has(&rehome_after(true), "Conf: Rehome");
    assert_eq!(rehome_after(false), Vec::<String>::new());
}

#[test]
fn an_unknown_target_expands_to_arenas_none_of_which_is_proven_to_be_it() {
    // `_1` is never assigned: its targets are unknown, i.e. every scoped arena of the body, and `_2` is older than `_8`.
    let b = one(vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(ArenaTarget::Current)),
        (R1, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Root, scoped: false }),
        (R1, StmtKind::Ref(RefOp::Rehome { dst: p(1), owner: ArenaTarget::Fresh(8), value: Operand::Move(p(1)), adaptive: false, keep: false })),
        (R1, exit_r1()),
        (R0, StmtKind::RegionExit(R0)),
    ]);
    has(&lease_only(&b), "Conf: Rehome");
}

/// The free owner `_8` is made after the scoped target `_2` on one path (`both`: on both paths) of a branch, then a lease.
fn joined_order(both: bool) -> Vec<String> {
    let free = (R1, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Root, scoped: false });
    let b = lbody(
        &env(),
        vec![
            vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), (R1, create_scoped(ArenaTarget::Current))],
            vec![free.clone()],
            if both { vec![free] } else { vec![] },
            vec![
                (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Fresh(8), target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false })),
                (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))),
                (R1, exit_r1()),
                (R0, StmtKind::RegionExit(R0)),
            ],
        ],
        vec![
            TermKind::Switch { value: Operand::Const(Const::Bool(true)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) },
            TermKind::Goto(BlockId(3)),
            TermKind::Goto(BlockId(3)),
            TermKind::Return,
        ],
    );
    lmsgs(&b).into_iter().filter(|m| m.contains("Conf:")).collect()
}

#[test]
fn creation_order_proved_on_one_path_of_a_join_is_not_a_proof() {
    has(&joined_order(false), "Conf: Create");
    assert_eq!(joined_order(true), Vec::<String>::new());
}

#[test]
fn a_target_made_in_the_loop_after_a_free_owner_is_not_older_than_it() {
    // Negative of the loop test: the free owner is made once before the loop, the scoped target on every iteration, so the
    // target is the younger arena and the older-target exemption must not apply.
    let free = (R1, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Root, scoped: false });
    let closure = (R1, StmtKind::Assign(p(0), Rvalue::Closure { function: "f".into(), captures: vec![Operand::Move(p(1))], modes: vec![crate::hir::CaptureMode::InPlace], owned_refs: vec![true], arena: ArenaTarget::Fresh(8) }));
    let b = lbody(
        &env(),
        vec![
            vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), free],
            vec![(R1, create_scoped(ArenaTarget::Current)), create_into(1, 2), closure],
            vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))],
        ],
        vec![TermKind::Goto(BlockId(1)), TermKind::Switch { value: Operand::Const(Const::Bool(true)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) }, TermKind::Return],
    );
    has(&lmsgs(&b), "Conf: closure capture");
}

#[test]
fn creation_order_is_proven_again_after_a_region_is_entered_again() {
    // The first pass's arenas are gone; both arenas of the second pass are made after the re-entry, target first. The
    // stale-order negative is `an_age_proof_does_not_survive_the_arena_instance_it_was_made_for`.
    let m = lmsgs(&capture_loop(true));
    assert!(!m.iter().any(|m| m.contains("Conf: closure capture")), "{m:?}");
}

#[test]
fn a_clone_into_a_variable_needs_carried_arenas_that_outlive_it() {
    // `_1` carries the kind of r2's arena; `_4` lives in r1, which is not inside r2.
    let b = one(vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R2)),
        (R2, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Current, target: ArenaTarget::Root, object: Operand::Const(Const::Int(0)), adaptive: false })),
        (R2, StmtKind::Ref(RefOp::Clone { dst: p(4), src: Operand::Copy(p(1)) })),
        (R2, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))),
        (R2, StmtKind::RegionExit(R2)),
        (R0, StmtKind::RegionExit(R0)),
    ]);
    has(&lmsgs(&b), "same-owner clone");
    // The clone is released by r2's arena, which ends before the variable's region does.
    has(&lmsgs(&b), "can end before the variable's region");
}

// --- same-owner Clone, stale flags, views, call destinations, L0/I1, initialisation (#412 review 3) ---

fn clone_into_var(src: Place, register: bool) -> Body {
    let mut v = vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Root, target: ArenaTarget::Root, object: Operand::Const(Const::Int(0)), adaptive: false })),
        (R1, StmtKind::Ref(RefOp::Clone { dst: p(4), src: Operand::Copy(src) })),
    ];
    if register {
        v.push((R1, StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: p(4), glue: DropGlue::RefSlot }));
    }
    v.extend([(R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
    one(v)
}

#[test]
fn a_clone_into_a_variable_needs_a_known_carrier_and_a_registered_release() {
    assert_clean(&clone_into_var(p(1), true));
    // The new lease has no owner that will release it.
    has(&lmsgs(&clone_into_var(p(1), false)), "never registered for release");
    // A source read through two class fields has no known owner: unknown is not "no obligations".
    let deep = Place { local: Local(4), proj: vec![Proj::Field(0), Proj::Field(1)] };
    has(&lease_only(&clone_into_var(deep, true)), "same-owner clone");
}

#[test]
fn a_reused_observation_local_forgets_the_flags_of_its_previous_observation() {
    // Observe #1 (flag _7), then observe #2 into the same `_5` with flag `_9`; a switch on the first flag says nothing about #2.
    let mut b = lbody(
        &env(),
        vec![
            vec![
                (R0, StmtKind::RegionEnter(R0)),
                (R0, StmtKind::RegionEnter(R1)),
                (R1, create_scoped(ArenaTarget::Current)),
                create_into(1, 2),
                (R1, StmtKind::Observe { obs: Local(5), object: Local(6), absent: Local(7), value: Operand::Copy(p(1)) }),
                (R1, StmtKind::Observe { obs: Local(5), object: Local(6), absent: Local(9), value: Operand::Copy(p(1)) }),
                (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))),
            ],
            vec![(R1, StmtKind::ObservationRelease(Local(5)))],
            vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))],
        ],
        vec![TermKind::Switch { value: Operand::Copy(p(7)), cases: vec![(1, BlockId(2))], otherwise: BlockId(1) }, TermKind::Goto(BlockId(2)), TermKind::Return],
    );
    b.locals.push(local(env().boolean, LocalKind::Temp));
    // The second observation is still pinned when the stale flag sends control on: no pin is proven, and it outlives r1.
    // The "taken again" report fires either way; only a stale flag that refines the second observation to "absent" hides
    // the pin that is still held when `r1` ends, so require the reports that exist only with the flag invalidation.
    let m = lmsgs(&b);
    assert!(m.iter().any(|m| m.contains("outlives") || m.contains("no pin on every path") || m.contains("still holds its pin")), "{m:?}");
}


#[test]
fn a_call_result_never_overwrites_a_registered_ref_slot() {
    let b = lbody(
        &env(),
        vec![
            vec![
                (R0, StmtKind::RegionEnter(R0)),
                (R0, StmtKind::RegionEnter(R1)),
                (R1, StmtKind::Assign(p(4), Rvalue::Use(Operand::Const(Const::None)))),
                (R1, StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: p(4), glue: DropGlue::RefSlot }),
            ],
            vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))],
        ],
        vec![TermKind::Call { callee: "g".into(), args: vec![], hidden: vec![], dest: p(4), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }, TermKind::Return],
    );
    has(&lmsgs(&b), "overwritten by a call result");
}

fn free_roots(owner_first: bool, same: bool) -> Body {
    let (a, b) = (StmtKind::ArenaCreateDynamic { dst: Local(3), parent: ArenaTarget::Root, scoped: false }, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Root, scoped: false });
    let (owner, target) = if same { (ArenaTarget::Fresh(3), 3) } else { (ArenaTarget::Fresh(3), 8) };
    let order = if owner_first { vec![a, b] } else { vec![b, a] };
    let mut v = vec![(R0, StmtKind::RegionEnter(R0))];
    v.extend(order.into_iter().map(|k| (R0, k)));
    v.extend([(R0, StmtKind::RegisterStrongRoot { owner, arena: Local(target) }), (R0, StmtKind::RegionExit(R0))]);
    one(v)
}

#[test]
fn counted_roots_into_a_free_arena_obey_l0_and_i1() {
    has(&lmsgs(&free_roots(true, true)), "L0");
    has(&lmsgs(&free_roots(false, false)), "I1");
    assert_clean(&free_roots(true, false));
}

#[test]
fn an_uncounted_same_arena_reference_is_not_an_l0_violation() {
    // `Create` with source == target is a `RefKind::Arena` reference: uncounted, legitimate.
    let b = one(vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(ArenaTarget::Current)),
        (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Fresh(2), target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false })),
        (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))),
        (R1, exit_r1()),
        (R0, StmtKind::RegionExit(R0)),
    ]);
    assert_clean(&b);
}


// --- clone registration, unknown carriers, closure confinement (#412 review 4) ---

/// `_1 = Create`, then `Clone _4 <- _1` in r1, then `reg` in r1, `_1` dropped, regions closed.
fn clone_registered(reg: Vec<(RegionId, StmtKind)>) -> Body {
    let mut v = vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Root, target: ArenaTarget::Root, object: Operand::Const(Const::Int(0)), adaptive: false })),
        (R1, StmtKind::Ref(RefOp::Clone { dst: p(4), src: Operand::Copy(p(1)) })),
    ];
    v.extend(reg);
    v.extend([(R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
    one(v)
}

fn reg(arena: ArenaTarget) -> (RegionId, StmtKind) {
    (R1, StmtKind::RegisterDrop { arena, place: p(4), glue: DropGlue::RefSlot })
}

#[test]
fn a_clone_is_released_by_exactly_the_arena_that_owns_it() {
    assert_clean(&clone_registered(vec![reg(ArenaTarget::Current)]));
    // The outer region releases it after the variable's region ended; the root never does.
    has(&lmsgs(&clone_registered(vec![reg(ArenaTarget::Region(R0))])), "not in the arena that owns it");
    has(&lmsgs(&clone_registered(vec![reg(ArenaTarget::Root)])), "not in the arena that owns it");
    // Twice would release the lease twice.
    has(&lmsgs(&clone_registered(vec![reg(ArenaTarget::Current), reg(ArenaTarget::Current)])), "registered for release twice");
    // Never: the region ends with the obligation pending.
    has(&lmsgs(&clone_registered(vec![])), "never registered for release");
}

#[test]
fn a_return_with_a_clone_still_pending_is_rejected() {
    let mut b = one(vec![
        (R0, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Root, target: ArenaTarget::Root, object: Operand::Const(Const::Int(0)), adaptive: false })),
        (R0, StmtKind::Ref(RefOp::Clone { dst: p(4), src: Operand::Copy(p(1)) })),
        (R0, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))),
    ]);
    b.abi.caller_parent = true;
    has(&lmsgs(&b), "still waiting for its release registration");
}

#[test]
fn a_ref_whose_owner_cannot_be_resolved_is_unknown_not_empty() {
    // `Create` from `home(_4)` (not tracked): the temporary's carrier is unknown, so cloning it into a variable is rejected.
    let b = one(vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Home(Local(4)), target: ArenaTarget::Root, object: Operand::Const(Const::Int(0)), adaptive: false })),
        (R1, StmtKind::Ref(RefOp::Clone { dst: p(4), src: Operand::Copy(p(1)) })),
        reg(ArenaTarget::Current),
        (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))),
        (R1, exit_r1()),
        (R0, StmtKind::RegionExit(R0)),
    ]);
    has(&lmsgs(&b), "same-owner clone");
}

/// A closure that captures the Ref `_1` (target: the scoped arena), then `use_it` with the closure in `_6`.
fn captured(use_it: Option<TermKind>) -> Body {
    let head = vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(ArenaTarget::Current)),
        create_into(1, 2),
        (R1, StmtKind::Assign(p(6), Rvalue::Closure { function: "f".into(), captures: vec![Operand::Copy(p(1))], modes: vec![crate::hir::CaptureMode::ByValue], owned_refs: vec![false], arena: ArenaTarget::Current })),
        (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))),
    ];
    let tail = vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))];
    match use_it {
        Some(t) => lbody(&env(), vec![head, tail], vec![t, TermKind::Return]),
        None => {
            let mut h = head;
            h.push((R1, StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(6))))));
            h.extend(tail);
            let mut b = lbody(&env(), vec![h], vec![TermKind::Return]);
            b.locals[0].ty = env().handle;
            b
        }
    }
}

#[test]
fn a_closure_that_captured_a_scoped_ref_does_not_leave_the_body() {
    let call = TermKind::Call { callee: "g".into(), args: vec![Operand::Copy(p(6))], hidden: vec![], dest: p(0), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
    has(&lmsgs(&captured(Some(call))), "passed to a call");
    has(&lmsgs(&captured(None)), "returned");
}

// --- #414 review: pending overwrite, nested/field closure captures ---

fn clone_into_4() -> (RegionId, StmtKind) {
    (R1, StmtKind::Ref(RefOp::Clone { dst: p(4), src: Operand::Copy(p(1)) }))
}

#[test]
fn a_second_clone_into_a_slot_before_its_registration_loses_the_first_lease() {
    // Clone, Clone, RegisterDrop: one pending entry would hide that the first handle was overwritten without Release.
    has(&lmsgs(&clone_registered(vec![clone_into_4(), reg(ArenaTarget::Current)])), "overwritten before its release registration");
    // The same after the registration: the registered lease is dropped unreleased.
    has(&lmsgs(&clone_registered(vec![reg(ArenaTarget::Current), clone_into_4()])), "overwritten by a Clone");
}

fn closure_head() -> Vec<(RegionId, StmtKind)> {
    vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(ArenaTarget::Current)),
        create_into(1, 2),
        (R1, StmtKind::Assign(p(6), Rvalue::Closure { function: "f".into(), captures: vec![Operand::Copy(p(1))], modes: vec![crate::hir::CaptureMode::ByValue], owned_refs: vec![false], arena: ArenaTarget::Current })),
        (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))),
    ]
}

#[test]
fn a_closure_capturing_a_capturing_closure_does_not_leave_the_body() {
    // `_6` captured the scoped `Ref`; `_0` (an int-typed closure value, so only its captures speak) captured `_6`, and is passed on.
    let mut head = closure_head();
    head.push((R1, StmtKind::Assign(p(0), Rvalue::Closure { function: "g".into(), captures: vec![Operand::Copy(p(6))], modes: vec![crate::hir::CaptureMode::ByValue], owned_refs: vec![false], arena: ArenaTarget::Current })));
    let tail = vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))];
    let call = TermKind::Call { callee: "h".into(), args: vec![Operand::Copy(p(0))], hidden: vec![], dest: p(7), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
    has(&lmsgs(&lbody(&env(), vec![head, tail], vec![call, TermKind::Return])), "passed to a call");
}

#[test]
fn a_closure_stored_in_a_field_makes_its_holder_carry_the_captures() {
    let mut head = closure_head();
    head.push((R1, StmtKind::Assign(p(5), Rvalue::Use(Operand::Const(Const::Int(0))))));
    head.push((R1, StmtKind::Assign(Place { local: Local(5), proj: vec![Proj::Field(0)] }, Rvalue::Use(Operand::Copy(p(6))))));
    let tail = vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))];
    let call = TermKind::Call { callee: "g".into(), args: vec![Operand::Copy(p(5))], hidden: vec![], dest: p(0), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
    has(&lmsgs(&lbody(&env(), vec![head, tail], vec![call, TermKind::Return])), "passed to a call");
}

// --- #414 review 2: observation cleanup authority ---

/// Observe `_5`; on the present path register it in r1's arena (or not) and release it; join; observe `_5` again.
fn observed_twice(register_first: bool) -> Body {
    let observe = (R1, StmtKind::Observe { obs: Local(5), object: Local(6), absent: Local(7), value: Operand::Copy(p(1)) });
    let mut present = Vec::new();
    if register_first {
        present.push(register(ArenaTarget::Current));
    }
    present.push((R1, StmtKind::ObservationRelease(Local(5))));
    lbody(
        &env(),
        vec![
            vec![
                (R0, StmtKind::RegionEnter(R0)),
                (R0, StmtKind::RegionEnter(R1)),
                (R1, create_scoped(ArenaTarget::Current)),
                (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Current, target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false })),
                observe.clone(),
            ],
            present,
            vec![observe, (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))],
        ],
        vec![TermKind::Switch { value: Operand::Copy(p(7)), cases: vec![(1, BlockId(2))], otherwise: BlockId(1) }, TermKind::Goto(BlockId(2)), TermKind::Return],
    )
}

#[test]
fn a_released_observation_slot_is_not_reused_while_its_registration_can_still_consume_it() {
    // The release cleared the pin, but the arena's callback is still registered and reads `_5` when r1 dies.
    has(&lmsgs(&observed_twice(true)), "reused while its earlier registration");
    // Without the registration nothing can consume the slot later: no such report (the second take is unrelated).
    assert!(!lmsgs(&observed_twice(false)).iter().any(|m| m.contains("reused while")), "{:?}", lmsgs(&observed_twice(false)));
}

// --- #414 review 2: closure provenance through projected reads ---

/// `_6` captures the scoped `Ref`, is written into `_5.0`, read back into `_3`, and `_3` is then `tail`ed.
fn held_closure(tail: TermKind, read_back: bool) -> Body {
    let holder = Place { local: Local(5), proj: vec![Proj::Field(0)] };
    let mut head = closure_head();
    head.push((R1, StmtKind::Assign(p(5), Rvalue::Use(Operand::Const(Const::Int(0))))));
    head.push((R1, StmtKind::Assign(holder.clone(), Rvalue::Use(Operand::Copy(p(6))))));
    if read_back {
        head.push((R1, StmtKind::Assign(p(3), Rvalue::Use(Operand::Copy(holder)))));
    }
    lbody(&env(), vec![head, vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]], vec![tail, TermKind::Return])
}

fn call_of(arg: Operand) -> TermKind {
    TermKind::Call { callee: "g".into(), args: vec![arg], hidden: vec![], dest: p(7), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }
}

#[test]
fn a_closure_read_back_out_of_a_holder_still_carries_its_captures() {
    // `holder.callback = c; d = holder.callback; g(d)`: `d` has no captures of its own unless the read propagates them.
    has(&lmsgs(&held_closure(call_of(Operand::Copy(p(3))), true)), "passed to a call");
    // `g(holder.callback)`: a projected argument is no way around the check either.
    let projected = Place { local: Local(5), proj: vec![Proj::Field(0)] };
    has(&lmsgs(&held_closure(call_of(Operand::Copy(projected)), false)), "passed to a call");
}

// --- #414 final cleanup ---

#[test]
fn allocation_sites_stay_unique_in_a_block_longer_than_4096_statements() {
    // `(block << 12) | index` named statement 4096 of block 0 and statement 0 of block 1 the same site.
    let filler = vec![(R0, StmtKind::StorageLive(Local(1))); 4097];
    let b = lbody(&env(), vec![filler, vec![(R0, StmtKind::StorageLive(Local(1)))]], vec![TermKind::Goto(BlockId(1)), TermKind::Return]);
    let base = super::lease::site_bases(&b);
    assert!(b.blocks[0].stmts.len() > 4096, "the first block is long enough to overflow the old packing");
    let all: Vec<u32> = b.blocks.iter().enumerate().flat_map(|(bi, blk)| (0..blk.stmts.len()).map(move |si| (bi, si))).map(|(bi, si)| base[bi] + si as u32).collect();
    let unique: std::collections::BTreeSet<u32> = all.iter().copied().collect();
    assert_eq!(unique.len(), all.len(), "two statements share a site id");
    // The old key did collide here: statement 4096 of block 0 and statement 0 of block 1.
    assert_eq!((0u32 << 12) | 4096, (1u32 << 12) | 0);
}

#[test]
fn a_region_that_does_not_exist_is_a_verify_error_not_a_panic() {
    let valid = || one(vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionExit(R0))]);
    assert_clean(&valid());
    // Out-of-range metadata on a statement, a terminator and a local declaration: reported before the lease analysis
    // indexes `body.regions` with it.
    let mut stmt = valid();
    stmt.blocks[0].stmts[0].region = RegionId(99);
    has(&lmsgs(&stmt), "missing region r99");
    let mut term = valid();
    term.blocks[0].term.as_mut().unwrap().region = RegionId(99);
    has(&lmsgs(&term), "missing region r99");
    let mut local = valid();
    local.locals[1].region = RegionId(99);
    has(&lmsgs(&local), "missing region r99");
    // The case from the review: an `Observe` with valid operands but an out-of-range statement region.
    let mut observe = observed(vec![register(ArenaTarget::Current)], false);
    let at = observe.blocks[0].stmts.iter().position(|s| matches!(s.kind, StmtKind::Observe { .. })).unwrap();
    observe.blocks[0].stmts[at].region = RegionId(99);
    has(&lmsgs(&observe), "missing region r99");
}

/// `_6: closure` is the result of a call, then passed to a second call; `scoped` makes the body own a scoped arena.
fn closure_result(scoped: bool) -> (Env, Body) {
    let mut e = env();
    let ty = e.tcx.closure(vec![], e.int, crate::ty::ClosureKind::Fn, false, vec![]);
    let mut head = vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1))];
    if scoped {
        head.push((R1, create_scoped(ArenaTarget::Current)));
    }
    let call = |callee: &str, args: Vec<Operand>, dest: u32, next: u32| TermKind::Call { callee: callee.into(), args, hidden: vec![], dest: p(dest), target: Some(BlockId(next)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
    let mut b = lbody(
        &e,
        vec![head, vec![], vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]],
        vec![call("make", vec![], 6, 1), call("use_it", vec![Operand::Copy(p(6))], 7, 2), TermKind::Return],
    );
    b.locals[6].ty = ty;
    (e, b)
}

#[test]
fn a_closure_returned_by_a_call_is_possibly_capturing_a_scoped_arena() {
    // No interprocedural proof that the callee captured nothing from this body's scoped arena: passing the result on is
    // rejected while the body owns one, and an ordinary body is not affected.
    let (e, b) = closure_result(true);
    has(&messages(&e, &b), "passed to a call");
    let (e, b) = closure_result(false);
    let msgs = messages(&e, &b);
    assert!(msgs.iter().all(|m| m.starts_with("E2D short: argument 0 of use_it, of which nothing is known")), "unexpected non-env error: {msgs:?}");
}

#[test]
fn an_age_proof_does_not_survive_the_arena_instance_it_was_made_for() {
    // #414 review: scoped target T made under r1, then a free owner F; r1 ends and is entered again and T is made anew.
    // The new T is younger than F, so F's counted lease into it is not the "older target" case and must be checked
    // against `Scope(r1)` (F is outside it). Creating the arena again drops the age proof.
    let target = |_| (R1, create_scoped(ArenaTarget::Current));
    let free = (R0, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Root, scoped: false });
    let lease = (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Fresh(8), target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false }));
    let drop = (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1)))));
    let steps = |again: bool| {
        let mut v = vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), target(0), free.clone()];
        if again {
            v.extend([(R1, exit_r1()), (R0, StmtKind::RegionEnter(R1)), target(1)]);
        }
        v.extend([lease.clone(), drop.clone(), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
        one(v)
    };
    // Control: with the one target that really is older than nothing, F (made after T) still holds a lease into T from
    // outside `Scope(r1)`, so the plain order is already judged by the weak-lease rule (T older than F is exempt).
    let once = lmsgs(&steps(false));
    assert!(!once.iter().any(|m| m.contains("Conf: Create")), "an older target is the exempt case: {once:?}");
    // After the target is made again the exemption is withdrawn.
    has(&lmsgs(&steps(true)), "Conf: Create");
}

#[test]
fn a_closure_stored_into_a_holder_is_carried_by_an_alias_made_before_the_store() {
    // `_10 = _5` (alias), then `_5.0 = closure`, then `g(_10)`: the captures were recorded on `_5` only unless every
    // possible holder of the object is given them.
    let holder = Place { local: Local(5), proj: vec![Proj::Field(0)] };
    let e = env();
    let mut head = closure_head();
    head.push((R1, StmtKind::Assign(p(5), Rvalue::Use(Operand::Const(Const::Int(0))))));
    head.push((R1, StmtKind::Assign(p(10), Rvalue::Use(Operand::Copy(p(5))))));
    head.push((R1, StmtKind::Assign(holder, Rvalue::Use(Operand::Copy(p(6))))));
    let tail = vec![(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))];
    let mut b = lbody(&e, vec![head, tail], vec![call_of(Operand::Copy(p(10))), TermKind::Return]);
    assert_eq!(b.locals.len(), 10);
    b.locals.push(local(e.unit, LocalKind::Temp));
    has(&messages(&e, &b), "passed to a call");
}

/// `escape::check` keeps one open-region stack per block (`seen` is keyed by block), sound only if every path to a block
/// opens the same regions. `verify::walk_paths` enforces that for executable MIR; the analyses run on neutral
/// `Mode::Lifetimes` bodies, which the verifier never sees in production. So check the invariant on the whole corpus.
#[test]
fn lifetimes_mode_bodies_keep_the_region_stack_invariant_at_every_join() {
    fn collect(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect(&path, out);
            } else if path.extension().is_some_and(|e| e == "bork") {
                out.push(path);
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("programs");
    let (mut files, mut bad, mut bodies, mut skipped) = (Vec::new(), Vec::new(), 0usize, 0usize);
    collect(&root, &mut files);
    files.sort();
    for file in &files {
        let mut result = crate::frontend::check(&std::fs::read_to_string(file).unwrap());
        let (Some(hir), Some(report)) = (result.hir.take(), result.report.take()) else { continue };
        let Ok(mono) = crate::mono::specialise_for_analysis(&hir, &mut result.tcx, &report) else { continue };
        let Ok(results) = super::build::build_function_results_neutral(&mono, &result.tcx) else { continue };
        // The contracts of the program's own bodies, as production verifies it: a call with no contract that may reach a buffer is
        // (rightly) rejected as a use of a possibly relocated one, which says nothing about the structural checks counted here.
        let sums = super::Summaries::of(results.iter().filter_map(|r| r.as_ref().ok()), &result.tcx);
        for body in results.iter().filter_map(|r| r.as_ref().ok()) {
            bodies += 1;
            let errors = verify_with(body, &result.tcx, &sums);
            // `walk_paths` only runs on a body that passed the structural checks: those that did not are not evidence.
            skipped += errors.iter().filter(|e| !is_region_mismatch(e)).count().min(1);
            for e in errors.into_iter().filter(|e| is_region_mismatch(e)) {
                bad.push(format!("{}: {}: {}", file.display(), body.name, e.message));
            }
        }
    }
    assert!(bodies > 1000, "the corpus walk must reach real bodies, got {bodies}");
    assert!(bad.is_empty(), "region stacks differ at a join:\n{}", bad.join("\n"));
    assert!(skipped * 20 < bodies, "walk_paths was skipped for {skipped} of {bodies} bodies: the check is not evidence");
}

/// A body whose temp `_1` has the adaptive `Ref<i32>` type.
fn adaptive_body(e: &mut Env, stmts: Vec<StmtKind>) -> Body {
    let adaptive = e.tcx.adap_ref(e.int);
    let mut b = body(e, stmts, TermKind::Return);
    b.locals[1] = local(adaptive, LocalKind::Temp);
    b
}

fn create(adaptive: bool) -> StmtKind {
    StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Current, target: ArenaTarget::Root, object: Operand::Const(Const::Int(0)), adaptive })
}

#[test]
fn adaptive_flag_must_match_the_slot_type() {
    let mut e = env();
    let drop1 = StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))));
    let ok = adaptive_body(&mut e, vec![create(true), drop1.clone()]);
    assert!(!messages(&e, &ok).iter().any(|m| m.contains("adaptive")), "{:?}", messages(&e, &ok));
    let missing = adaptive_body(&mut e, vec![create(false), drop1.clone()]);
    has(&messages(&e, &missing), "`adaptive` = false");
    let spurious = body(&e, vec![create(true), drop1], TermKind::Return);
    has(&messages(&e, &spurious), "`adaptive` = true");
}

#[test]
fn clone_across_reference_types_is_rejected() {
    let mut e = env();
    let mut b = adaptive_body(&mut e, vec![create(true)]);
    let plain = e.handle;
    b.locals.push(local(plain, LocalKind::Temp));
    b.blocks[0].stmts.push(stmt(StmtKind::Ref(RefOp::Clone { dst: p(3), src: Operand::Copy(p(1)) })));
    has(&messages(&e, &b), "different reference types");
}

#[test]
fn printer_shows_the_adaptive_flag() {
    let mut e = env();
    let b = adaptive_body(&mut e, vec![create(true)]);
    assert!(print_body(&b, &e.tcx).contains("ref_create_adaptive"));
}

#[test]
fn adaptive_flag_on_a_slot_that_is_not_a_managed_reference_is_rejected() {
    let mut e = env();
    // `_1` is an `i32`: no reference type to check the flag against.
    let mut b = adaptive_body(&mut e, vec![create(true)]);
    b.locals[1] = local(e.int, LocalKind::Temp);
    let msgs = messages(&e, &b);
    assert!(msgs.iter().any(|m| m.contains("not a resolved managed-reference slot") || m.contains("not a bare Ref temporary")), "{msgs:?}");
    // A projection whose type cannot be resolved is rejected too, not waved through.
    let mut b = adaptive_body(&mut e, vec![create(true)]);
    b.blocks[0].stmts.push(stmt(StmtKind::Ref(RefOp::Store { slot: Place { local: Local(1), proj: vec![Proj::Field(7)] }, owner: ArenaTarget::Current, value: Operand::Const(Const::None), fresh: false, adaptive: true })));
    has(&messages(&e, &b), "not a resolved managed-reference slot");
}

#[test]
fn clone_from_an_unresolved_place_is_rejected() {
    let mut e = env();
    let mut b = adaptive_body(&mut e, vec![create(true)]);
    b.blocks[0].stmts.push(stmt(StmtKind::Ref(RefOp::Clone { dst: p(1), src: Operand::Copy(Place { local: Local(1), proj: vec![Proj::Field(3)] }) })));
    has(&messages(&e, &b), "cannot be compared");
}

#[test]
fn slot_load_and_take_keep_the_reference_type_of_the_buffer_element() {
    // `Buf` is a prelude type, so the types come from a checked program rather than the bare `env()`.
    let mut tcx = crate::frontend::check("fun main() {\n var v = Vec::<i32>()\n v.push(1)\n}\n").tcx;
    let (int, unit, boolean) = (tcx.prim_id(Prim::I32), tcx.prim_id(Prim::Unit), tcx.prim_id(Prim::Bool));
    let handle = tcx.arena_ref(int);
    let mut e = Env { tcx, int, unit, handle, boolean };
    let plain_buf = e.tcx.buf_of(e.handle);
    for op in [IntrinsicOp::SlotLoad, IntrinsicOp::SlotTake] {
        // `Buf<ArenaRef<i32>>` read into an adaptive `Ref<i32>` temporary, and the matching-type control.
        let load = |dst_adaptive: bool, e: &mut Env| {
            let mut b = if dst_adaptive { adaptive_body(e, vec![]) } else { body(e, vec![], TermKind::Return) };
            b.locals.push(local(plain_buf, LocalKind::Var));
            b.blocks[0].stmts.push(stmt(StmtKind::Intrinsic { dst: Some(p(1)), op, args: vec![Operand::Copy(p(3)), Operand::Const(Const::Int(0))], arena: None }));
            messages(e, &b)
        };
        has(&load(true, &mut e), "writes a different reference type");
        assert!(!load(false, &mut e).iter().any(|m| m.contains("different reference type")), "{op:?}");
    }
}

/// Same reference kind, different target: `ArenaRef<i32>` against `ArenaRef<bool>` (and `Ref` likewise).
#[test]
fn same_kind_different_target_is_rejected_for_clone_move_and_slot_ops() {
    let mut tcx = crate::frontend::check("fun main() {\n var v = Vec::<i32>()\n v.push(1)\n}\n").tcx;
    let (int, unit, boolean) = (tcx.prim_id(Prim::I32), tcx.prim_id(Prim::Unit), tcx.prim_id(Prim::Bool));
    let handle = tcx.arena_ref(int);
    let mut e = Env { tcx, int, unit, handle, boolean };
    for adaptive in [false, true] {
        let (a, b) = if adaptive { (e.tcx.adap_ref(int), e.tcx.adap_ref(boolean)) } else { (e.tcx.arena_ref(int), e.tcx.arena_ref(boolean)) };
        let buf_a = e.tcx.buf_of(a);
        // `_1: a`, `_3: b`, `_4: Buf<a>`; a second `a` temp `_5` is the matching-type control.
        let setup = |e: &Env, stmts: Vec<StmtKind>| {
            let mut body = body(e, vec![], TermKind::Return);
            body.locals[1] = local(a, LocalKind::Temp);
            body.locals.extend([local(b, LocalKind::Temp), local(buf_a, LocalKind::Var), local(a, LocalKind::Temp)]);
            body.blocks[0].stmts.extend(stmts.into_iter().map(stmt));
            body
        };
        let has_mismatch = |msgs: &[String]| msgs.iter().any(|m| m.contains("different reference type"));
        let clone = |dst: u32, src: u32| StmtKind::Ref(RefOp::Clone { dst: p(dst), src: Operand::Copy(p(src)) });
        let reborrow = |dst: u32, src: u32| StmtKind::Ref(RefOp::Clone { dst: p(dst), src: Operand::Reborrow(p(src)) });
        let move_out = |dst: u32, src: u32| StmtKind::Ref(RefOp::MoveOut { dst: p(dst), src: p(src) });
        let slot = |op, dst: Option<u32>, args: Vec<Operand>, arena| StmtKind::Intrinsic { dst: dst.map(p), op, args, arena };
        for (name, mismatch, control) in [
            ("Clone", clone(3, 1), clone(5, 1)),
            ("Clone of a Reborrow", reborrow(3, 1), reborrow(5, 1)),
            ("MoveOut", move_out(3, 1), move_out(5, 1)),
            ("SlotLoad", slot(IntrinsicOp::SlotLoad, Some(3), vec![Operand::Copy(p(4)), Operand::Const(Const::Int(0))], None), slot(IntrinsicOp::SlotLoad, Some(5), vec![Operand::Copy(p(4)), Operand::Const(Const::Int(0))], None)),
            ("SlotTake", slot(IntrinsicOp::SlotTake, Some(3), vec![Operand::Copy(p(4)), Operand::Const(Const::Int(0))], None), slot(IntrinsicOp::SlotTake, Some(5), vec![Operand::Copy(p(4)), Operand::Const(Const::Int(0))], None)),
            ("SlotStore", slot(IntrinsicOp::SlotStore, None, vec![Operand::Copy(p(4)), Operand::Const(Const::Int(0)), Operand::Copy(p(3))], Some(ArenaTarget::Current)), slot(IntrinsicOp::SlotStore, None, vec![Operand::Copy(p(4)), Operand::Const(Const::Int(0)), Operand::Copy(p(5))], Some(ArenaTarget::Current))),
        ] {
            assert!(has_mismatch(&messages(&e, &setup(&e, vec![mismatch]))), "{name} (adaptive = {adaptive}): different target not rejected");
            let ok = messages(&e, &setup(&e, vec![control]));
            assert!(!has_mismatch(&ok), "{name} (adaptive = {adaptive}): matching types rejected: {ok:?}");
        }
    }
}

// --- a returned `Ref` keeps its known carrier arenas when another hidden operand is not identified (#390) ---

/// `_1 = g(Current, ObjectArena(_6))` in r1: `_6` is never allocated, so the second operand names no arena and the result's
/// carrier is `{Lex(r1)}` plus an unknown one, not just the unknown one. `_10` (a temporary of r0) is cloned from it, then
/// either dropped before r1 ends (`drop_first`) or still live when r1 ends.
fn returned_ref_with_unknown_operand(drop_first: bool) -> Body {
    let e = env();
    let call = TermKind::Call { callee: "g".into(), args: vec![], hidden: vec![ArenaTarget::Current, ArenaTarget::ObjectArena(Local(4))], dest: p(1), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
    let mut tail = vec![(R1, StmtKind::Ref(RefOp::Clone { dst: p(10), src: Operand::Copy(p(1)) })), (R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1)))))];
    if drop_first {
        tail.push((R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(10))))));
    }
    tail.extend([(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
    if !drop_first {
        tail.push((R0, StmtKind::Ref(RefOp::Drop(Operand::Move(p(10))))));
    }
    let mut b = lbody(&e, vec![vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1))], tail], vec![call, TermKind::Return]);
    b.blocks[0].term.as_mut().unwrap().region = R1;
    b.locals.push(local(e.handle, LocalKind::Temp));
    b
}

#[test]
fn an_unidentified_hidden_operand_adds_a_carrier_without_erasing_the_known_ones() {
    has(&lmsgs(&returned_ref_with_unknown_operand(false)), "whose kind it carries");
    assert!(!lmsgs(&returned_ref_with_unknown_operand(true)).iter().any(|m| m.contains("whose kind it carries")));
}

#[test]
fn a_clone_is_a_counted_lease_of_its_lexical_owner_whatever_the_source_was() {
    // `_1` points into the scoped arena `_2` (parent r1) and is cloned in r0, outside `Scope(r1)`. `Clone` charges the clone to
    // the lexical owner of the destination as a counted lease (no `Weak`/`Arena` exemption: `clone_same_owner` keeps the
    // source's kind), so the classification the source had cannot make it acceptable. The owner must lie in `Scope(parent)`.
    let outside = lbody(
        &env(),
        vec![vec![
            (R0, StmtKind::RegionEnter(R0)),
            (R0, StmtKind::RegionEnter(R1)),
            (R1, create_scoped(ArenaTarget::Current)),
            create_into(1, 2),
            (R1, exit_r1()),
            (R0, StmtKind::Ref(RefOp::Clone { dst: p(4), src: Operand::Copy(p(1)) })),
            (R0, StmtKind::RegionExit(R0)),
        ]],
        vec![TermKind::Return],
    );
    has(&lease_only(&outside), "Conf: Clone");
    // The same clone made inside the parent's scope is accepted by `Conf`.
    let inside = lbody(
        &env(),
        vec![vec![
            (R0, StmtKind::RegionEnter(R0)),
            (R0, StmtKind::RegionEnter(R1)),
            (R1, create_scoped(ArenaTarget::Current)),
            create_into(1, 2),
            (R1, StmtKind::Ref(RefOp::Clone { dst: p(4), src: Operand::Copy(p(1)) })),
            (R1, exit_r1()),
            (R0, StmtKind::RegionExit(R0)),
        ]],
        vec![TermKind::Return],
    );
    assert!(!lease_only(&inside).iter().any(|m| m.contains("Conf: Clone")), "{:?}", lease_only(&inside));
}

// ---- #468 D1: clone ownership contracts. The three "earlier instance" dimensions are kept apart: the instance of the
// TARGET arena (`ref_old`), of the lease OWNER, and of the arena that does the CLEANUP. Each has a negative that breaks only
// that dimension and a positive that differs from it only in the instance; the fixtures go through `verify`.

/// `Store` of `_1` into the var `_4`, owned by the free arena `_8` (created after the scoped `_2`, so `_8` is younger: Weak).
/// `old_target`: `_1` names the first `_2`, which is created again before `_8`.
fn store_after(old_target: bool) -> Vec<String> {
    let free = (R1, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Root, scoped: false });
    let store = (R1, StmtKind::Ref(RefOp::Store { slot: p(4), owner: ArenaTarget::Fresh(8), value: Operand::Move(p(1)), fresh: false, adaptive: false }));
    let mut v = vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), (R1, create_scoped(ArenaTarget::Current))];
    if old_target {
        v.extend([create_into(1, 2), (R1, create_scoped(ArenaTarget::Current)), free, store]);
    } else {
        v.extend([(R1, create_scoped(ArenaTarget::Current)), free, create_into(1, 2), store]);
    }
    v.extend([(R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
    lease_only(&one(v)).into_iter().filter(|m| m.contains("Conf:")).collect()
}

#[test]
fn d1_a_store_of_a_ref_to_an_earlier_target_instance_is_not_excused_by_the_current_order() {
    has(&store_after(true), "Conf: Store");
    assert_eq!(store_after(false), Vec::<String>::new());
}

/// `Store` of `_1` (a current-instance target `_2`) owned by the object `_10`, a text allocated in the free arena `_8`.
/// `old_owner`: `_10` was allocated in the first `_8`, which is created again before the store.
fn store_owned_by_object(old_owner: bool) -> Vec<String> {
    let mut e = env();
    let text = e.tcx.string(false);
    let free = (R1, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Root, scoped: false });
    let alloc = (R1, StmtKind::Alloc { dst: p(10), kind: AllocKind::String, arena: ArenaTarget::Fresh(8) });
    let store = (R1, StmtKind::Ref(RefOp::Store { slot: p(4), owner: ArenaTarget::ObjectArena(Local(10)), value: Operand::Move(p(1)), fresh: false, adaptive: false }));
    let mut v = vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), free.clone(), (R1, create_scoped(ArenaTarget::Current))];
    v.extend(if old_owner { [alloc, free] } else { [free, alloc] });
    v.extend([create_into(1, 2), store, (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
    let mut b = lbody(&e, vec![v], vec![TermKind::Return]);
    b.locals.push(local(text, LocalKind::Val));
    messages(&e, &b).into_iter().filter(|m| m.contains("Conf:")).collect()
}

#[test]
fn d1_a_store_owned_by_an_object_of_an_earlier_owner_instance_is_not_excused_by_the_current_order() {
    has(&store_owned_by_object(true), "Conf: Store");
    assert_eq!(store_owned_by_object(false), Vec::<String>::new());
}

#[test]
fn d1_target_and_owner_instances_are_independent() {
    // An old target with a current owner and a current target with an old owner are each rejected by their own fact: neither
    // dimension is proof for the other, and a body that is current on both sides is the only clean one.
    assert!(!store_after(true).is_empty() && !store_owned_by_object(true).is_empty());
    assert!(store_after(false).is_empty() && store_owned_by_object(false).is_empty());
}

// The third dimension, the instance of the CLEANUP arena, is an SP fact (`stale_reg`/`Ident::Old`), not a Conf one: a pin
// registered in the registry of an earlier instance verifies but protects nothing. It is pinned, apart from target and
// owner, by `an_observation_registered_in_an_earlier_arena_instance_is_not_protected_by_the_new_roots` and
// `an_observation_registered_in_the_arena_of_an_earlier_object_is_not_protected_by_the_new_roots` (`safepoint.rs`).

/// `Clone→Temp→Move→Val` and `Clone→Val` of the same `Ref`: the same contract (no Rehome, one registration in the owning
/// arena, one drop), whatever the MIR shape.
fn d1_clone_into_var(via_temp: bool, register: bool) -> Vec<String> {
    let mut v = vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), (R1, create_scoped(ArenaTarget::Current)), create_into(1, 2)];
    if via_temp {
        v.extend([
            (R1, StmtKind::Ref(RefOp::Clone { dst: p(10), src: Operand::Copy(p(1)) })),
            (R1, StmtKind::Assign(p(4), Rvalue::Use(Operand::Move(p(10))))),
        ]);
    } else {
        v.push((R1, StmtKind::Ref(RefOp::Clone { dst: p(4), src: Operand::Copy(p(1)) })));
    }
    if register {
        v.push((R1, StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: p(4), glue: DropGlue::RefSlot }));
    }
    v.extend([(R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
    let e = env();
    let mut b = lbody(&e, vec![v], vec![TermKind::Return]);
    b.locals.push(local(e.handle, LocalKind::Temp));
    messages(&e, &b)
}

#[test]
fn d1_a_protected_clone_has_the_same_contract_through_a_temp_or_directly() {
    // Positive: same verdict, no Rehome, one registration.
    assert_eq!(d1_clone_into_var(false, true), Vec::<String>::new());
    assert_eq!(d1_clone_into_var(true, true), Vec::<String>::new());
    // Control: a direct Clone without the registration is rejected.
    has(&d1_clone_into_var(false, false), "never registered");
}

/// #468 D2 (was RED in D1): the same missing registration through `Clone -> Temp -> Move -> Val` is rejected, like the direct
/// `Clone -> Val`. Before D2 `pending` was set only for a Clone written straight into a `Val`/`Var`; `moved_lease` now creates
/// the obligation when a live `Ref` temporary is moved into a variable. The builder always registered it (D0 MIR of
/// `val b = id(a)`), so this closed a missing proof, not a reproduced leak.
#[test]
fn d2_a_clone_moved_through_a_temp_into_a_variable_needs_its_registration_too() {
    has(&d1_clone_into_var(true, false), "never registered");
}


// ---- #468 D1 (batch 2): cleanup obligations through temps, branches and legal hand-over; takeover; persistent slots ----

fn clone_to(dst: u32) -> (RegionId, StmtKind) {
    (R1, StmtKind::Ref(RefOp::Clone { dst: p(dst), src: Operand::Copy(p(1)) }))
}

fn mv_ref(dst: u32, src: u32) -> (RegionId, StmtKind) {
    (R1, StmtKind::Assign(p(dst), Rvalue::Use(Operand::Move(p(src)))))
}

fn reg_slot(slot: u32) -> (RegionId, StmtKind) {
    (R1, StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: p(slot), glue: DropGlue::RefSlot })
}

fn open_r1() -> Vec<(RegionId, StmtKind)> {
    vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Root, target: ArenaTarget::Root, object: Operand::Const(Const::Int(0)), adaptive: false })),
    ]
}

fn close_r1() -> Vec<(RegionId, StmtKind)> {
    vec![(R1, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]
}

/// One block: `open_r1`, `mid`, `close_r1`; two extra Ref temps `_10`, `_11`.
fn flow(mid: Vec<(RegionId, StmtKind)>) -> Vec<String> {
    let mut v = open_r1();
    v.extend(mid);
    v.extend(close_r1());
    let e = env();
    let mut b = lbody(&e, vec![v], vec![TermKind::Return]);
    b.locals.push(local(e.handle, LocalKind::Temp));
    b.locals.push(local(e.handle, LocalKind::Temp));
    messages(&e, &b)
}

#[test]
fn d1_cleanup_through_a_temp_green() {
    // Clone -> Temp -> Move -> Val with its registration, and the same through two temps.
    assert_eq!(flow(vec![clone_to(10), mv_ref(4, 10), reg_slot(4)]), Vec::<String>::new());
    assert_eq!(flow(vec![clone_to(10), mv_ref(11, 10), mv_ref(4, 11), reg_slot(4)]), Vec::<String>::new());
}

#[test]
fn d1_cleanup_obligation_is_not_an_unconditional_register_drop() {
    // The lease of the temp is handed over, not registered: into a Ref slot by `Store` (the slot's protocol releases it), and
    // into a callee as an argument. Both stay accepted.
    let store = (R1, StmtKind::Ref(RefOp::Store { slot: p(4), owner: ArenaTarget::Current, value: Operand::Move(p(10)), fresh: false, adaptive: false }));
    let init = (R1, StmtKind::Assign(p(4), Rvalue::Use(Operand::Const(Const::None))));
    assert_eq!(flow(vec![init.clone(), reg_slot(4), clone_to(10), store]), Vec::<String>::new());
    let call = (R1, StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0)))));
    let _ = call;
    let b = {
        let mut v = open_r1();
        v.push(clone_to(10));
        let mut tail = close_r1();
        let e = env();
        let mut blocks = vec![v, vec![]];
        blocks[1].append(&mut tail);
        let mut b = lbody(&e, blocks, vec![TermKind::Call { callee: "g".into(), args: vec![Operand::Move(p(10))], hidden: vec![], dest: p(0), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }, TermKind::Return]);
        b.locals.push(local(e.handle, LocalKind::Temp));
        b.locals.push(local(e.handle, LocalKind::Temp));
        b
    };
    assert_eq!(messages(&env(), &b), Vec::<String>::new());
}

#[test]
fn d1_no_double_cleanup_through_a_temp() {
    let m = flow(vec![clone_to(10), mv_ref(4, 10), reg_slot(4), reg_slot(4)]);
    has(&m, "registered for release twice");
}

#[test]
fn d1_direct_clone_without_cleanup_is_t1_and_through_a_temp_it_is_the_same_obligation() {
    has(&flow(vec![clone_to(4)]), "never registered");
}

/// A diamond: `head` then a branch to `a` / `b` (each a list of steps), joined, then `close_r1`.
fn diamond_flow(a: Vec<(RegionId, StmtKind)>, b: Vec<(RegionId, StmtKind)>) -> Vec<String> {
    let e = env();
    let mut blocks = vec![open_r1(), a, b, close_r1()];
    blocks[0].push((R1, StmtKind::Assign(p(7), Rvalue::Use(Operand::Const(Const::Bool(true))))));
    let mut body = lbody(&e, blocks, vec![TermKind::Switch { value: Operand::Copy(p(7)), cases: vec![(1, BlockId(2))], otherwise: BlockId(1) }, TermKind::Goto(BlockId(3)), TermKind::Goto(BlockId(3)), TermKind::Return]);
    body.locals.push(local(e.handle, LocalKind::Temp));
    body.locals.push(local(e.handle, LocalKind::Temp));
    messages(&e, &body)
}

#[test]
fn d1_obligation_at_a_join_of_branches() {
    // Only one branch carries a lease: it is released there, the other branch has nothing to release.
    assert_eq!(diamond_flow(vec![clone_to(4), reg_slot(4)], vec![]), Vec::<String>::new());
    // Both release their own.
    assert_eq!(diamond_flow(vec![clone_to(4), reg_slot(4)], vec![clone_to(4), reg_slot(4)]), Vec::<String>::new());
    // One branch leaves it unregistered: the join keeps the obligation.
    has(&diamond_flow(vec![clone_to(4), reg_slot(4)], vec![clone_to(4)]), "never registered");
    has(&diamond_flow(vec![clone_to(4)], vec![]), "never registered");
}

#[test]
fn d1_obligation_of_a_temp_at_a_join_of_branches() {
    // Same shapes through a temp, with the registration: clean. Without it on one branch: `d2_temp_obligation_survives_the_join_of_branches`.
    assert_eq!(diamond_flow(vec![clone_to(10), mv_ref(4, 10), reg_slot(4)], vec![]), Vec::<String>::new());
}

/// #468 D2: the obligation survives a move through a temp and the join of branches (one branch leaves it unregistered).
#[test]
fn d2_temp_obligation_survives_the_join_of_branches() {
    let m = diamond_flow(vec![clone_to(10), mv_ref(4, 10), reg_slot(4)], vec![clone_to(10), mv_ref(4, 10)]);
    has(&m, "never registered");
}

/// #468 D2: several moves through temps keep the obligation.
#[test]
fn d2_obligation_survives_several_moves_through_temps() {
    has(&flow(vec![clone_to(10), mv_ref(11, 10), mv_ref(4, 11)]), "never registered");
}

#[test]
fn d1_a_clone_temp_that_goes_nowhere_is_a_leak() {
    // The existing live-temporary protocol: a temp lease that is neither consumed nor handed over.
    has(&flow(vec![clone_to(10)]), "unconsumed Ref temporaries");
}

// ---- takeover: who may hold the lease of a value (Store / Rehome), and what the protocol demands of the hand-over ----

/// A scoped target `_2` (parent r1, so `Scope(parent)` = r1 and below), a lease `_1` into it, then `step`. Returns the Conf messages.
fn takeover(owner: ArenaTarget, before: Vec<(RegionId, StmtKind)>, step: fn(ArenaTarget) -> StmtKind) -> Vec<String> {
    let mut v = vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1))];
    v.extend(before);
    v.extend([(R1, create_scoped(ArenaTarget::Current)), create_into(1, 2), (R1, step(owner)), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))]);
    lease_only(&one(v)).into_iter().filter(|m| m.contains("Conf:")).collect()
}

fn store_into_4(owner: ArenaTarget) -> StmtKind {
    StmtKind::Ref(RefOp::Store { slot: p(4), owner, value: Operand::Move(p(1)), fresh: false, adaptive: false })
}

fn rehome_1(owner: ArenaTarget) -> StmtKind {
    StmtKind::Ref(RefOp::Rehome { dst: p(1), owner, value: Operand::Move(p(1)), adaptive: false, keep: false })
}

fn free8() -> (RegionId, StmtKind) {
    (R1, StmtKind::ArenaCreateDynamic { dst: Local(8), parent: ArenaTarget::Root, scoped: false })
}

/// #591: a kept handle has the class its source had, so its new owner gets no exemption for a `Weak` lease. (A dynamic arena is no owner for one at all.)
#[test]
fn a_kept_handle_is_judged_as_counted() {
    let kept = |owner| StmtKind::Ref(RefOp::Rehome { dst: p(1), owner, value: Operand::Move(p(1)), adaptive: false, keep: true });
    let after = |step: fn(ArenaTarget) -> StmtKind| {
        let v = vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), (R1, create_scoped(ArenaTarget::Current)), free8(), create_into(1, 2), (R1, step(ArenaTarget::Fresh(8))), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))];
        lease_only(&one(v))
    };
    assert_eq!(after(rehome_1).iter().filter(|m| m.contains("Conf:")).count(), 0);
    has(&after(kept), "Conf: Rehome");
    has(&after(kept), "T1: a Rehome that keeps the handle names Fresh(8)");
    // A scoped target does not leave its parent either way.
    has(&takeover(ArenaTarget::Region(R0), vec![], kept), "Conf: Rehome");
}

/// `Region` is no proof of an owner in this body: one that opens no arena stands for that of a region further out, or for that of the caller.
#[test]
fn a_kept_handle_names_a_region_with_an_arena() {
    let kept = |owner| StmtKind::Ref(RefOp::Rehome { dst: p(1), owner, value: Operand::Move(p(1)), adaptive: false, keep: true });
    let named = |open: &[RegionId], owner| {
        let mut v: Vec<_> = open.iter().map(|r| (*r, StmtKind::RegionEnter(*r))).collect();
        v.push((R1, kept(ArenaTarget::Region(owner))));
        lease_only(&one(v)).into_iter().filter(|m| m.contains("T1: a Rehome that keeps")).count()
    };
    assert_eq!(named(&[R0, R1], R0), 0);
    // Its own; one without an arena; the one whose arena the statement uses already; and one that a region without an arena would leave to the caller.
    // Last, one that is open but not around the statement.
    assert_eq!([named(&[R0, R1], R1), named(&[R0], R1), named(&[R0], R0), named(&[R1], R0), named(&[R0, R1, R2], R2)], [1; 5]);
}

#[test]
fn d1_takeover_by_the_proven_owner_is_clean_and_by_an_outer_one_is_rejected_at_the_store() {
    // The same proven owner (the arena the target hangs from): fine.
    assert_eq!(takeover(ArenaTarget::Current, vec![], store_into_4), Vec::<String>::new());
    // An owner outside Scope(parent) of the target, without a transfer: rejected where it is stored.
    has(&takeover(ArenaTarget::Region(R0), vec![], store_into_4), "Conf: Store");
    // An owner that cannot be named is not proof.
    has(&takeover(ArenaTarget::Home(Local(4)), vec![], store_into_4), "Conf: Store");
}

#[test]
fn d1_takeover_by_another_owner_needs_the_transfer_and_the_transfer_is_checked_where_it_happens() {
    // A free arena made BEFORE the target is older: a counted lease from an arena outside the scope: rejected at the Rehome.
    let m = takeover(ArenaTarget::Fresh(8), vec![free8()], rehome_1);
    has(&m, "Conf: Rehome");
    // Made AFTER the target it is the younger one: a Weak lease, accepted.
    let after = |owner| {
        let mut v = vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), (R1, create_scoped(ArenaTarget::Current)), free8(), create_into(1, 2), (R1, rehome_1(owner)), (R1, exit_r1()), (R0, StmtKind::RegionExit(R0))];
        let _ = &mut v;
        lease_only(&one(v)).into_iter().filter(|m| m.contains("Conf:")).collect::<Vec<_>>()
    };
    assert_eq!(after(ArenaTarget::Fresh(8)), Vec::<String>::new());
    // The Store that follows a rejected hand-over names the same owner and is rejected too, not silently fixed up.
    has(&takeover(ArenaTarget::Fresh(8), vec![free8()], store_into_4), "Conf: Store");
}

#[test]
fn d1_a_ref_slot_written_without_the_store_protocol_is_t1_where_it_is_written() {
    // The transfer is missing: a plain move into a registered Ref variable, and a plain write of a Ref field.
    let m = flow(vec![(R1, StmtKind::Assign(p(4), Rvalue::Use(Operand::Const(Const::None)))), reg_slot(4), clone_to(10), mv_ref(4, 10)]);
    has(&m, "overwritten without releasing");
    let ok = flow(vec![(R1, StmtKind::Assign(p(4), Rvalue::Use(Operand::Const(Const::None)))), reg_slot(4), clone_to(10), (R1, store_into_4_value(10))]);
    assert_eq!(ok, Vec::<String>::new());
}

fn store_into_4_value(src: u32) -> StmtKind {
    StmtKind::Ref(RefOp::Store { slot: p(4), owner: ArenaTarget::Current, value: Operand::Move(p(src)), fresh: false, adaptive: false })
}

// ---- persistent slots: initialisation (`fresh`) versus overwrite ----

/// `_10` is an object of class `H` (one Ref field) allocated in this body; each step is a `Store` into `_10.0` of a clone
/// of `_1` (`fresh` says whether the store claims the slot is empty). Returns the T1 messages of the lease analysis.
fn field_stores(steps: &[bool], alloc: bool) -> Vec<String> {
    let e = env();
    let slot = Place { local: Local(10), proj: vec![Proj::Field(0)] };
    let mut v = open_r1();
    if alloc {
        v.push((R1, StmtKind::Alloc { dst: p(10), kind: AllocKind::Object { class: "H".into() }, arena: ArenaTarget::Current }));
    }
    for fresh in steps {
        v.push(clone_to(11));
        v.push((R1, StmtKind::Ref(RefOp::Store { slot: slot.clone(), owner: ArenaTarget::Current, value: Operand::Move(p(11)), fresh: *fresh, adaptive: false })));
    }
    v.extend(close_r1());
    let mut b = lbody(&e, vec![v], vec![TermKind::Return]);
    b.locals.push(local(e.unit, LocalKind::Temp));
    b.locals.push(local(e.handle, LocalKind::Temp));
    b.classes = std::rc::Rc::new(std::collections::HashMap::from([("H".to_string(), vec![e.handle])]));
    lease_only(&b).into_iter().filter(|m| m.starts_with("T1:")).collect()
}

#[test]
fn d1_a_fresh_store_initialises_once_and_an_overwrite_is_a_plain_store() {
    // Initialisation of an empty field of an object allocated here.
    assert_eq!(field_stores(&[true], true), Vec::<String>::new());
    // The field is written again: a second `fresh` store would discard a lease without a release.
    has(&field_stores(&[true, true], true), "not proven to hit an empty slot");
    // The overwrite is a normal store: it releases the old lease, and is accepted.
    assert_eq!(field_stores(&[true, false], true), Vec::<String>::new());
    // A `fresh` store into a slot nobody proved empty (no allocation here) is rejected.
    has(&field_stores(&[true], false), "not proven to hit an empty slot");
    // An overwrite of such a slot needs no emptiness proof.
    assert_eq!(field_stores(&[false], false), Vec::<String>::new());
}

// ---- ABI: the lease of a call result and of an argument ----

/// `g(move _10)` writes its result into `dst`; then `after` runs in the continuation block.
fn call_result(dst: u32, after: Vec<(RegionId, StmtKind)>) -> Vec<String> {
    let e = env();
    let mut head = open_r1();
    head.push(clone_to(10));
    let mut tail = after;
    tail.extend(close_r1());
    let mut b = lbody(&e, vec![head, tail], vec![TermKind::Call { callee: "g".into(), args: vec![Operand::Move(p(10))], hidden: vec![], dest: p(dst), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }, TermKind::Return]);
    // The call is made in the region of the statements before it.
    b.blocks[0].term.as_mut().unwrap().region = R1;
    b.locals.push(local(e.handle, LocalKind::Temp));
    b.locals.push(local(e.handle, LocalKind::Temp));
    messages(&e, &b)
}

#[test]
fn d1_abi_a_moved_argument_is_the_callees_and_the_result_is_released_by_its_registration() {
    // The callee takes the argument; the result lands in a variable that is registered for release.
    assert_eq!(call_result(4, vec![reg_slot(4)]), Vec::<String>::new());
    // The argument is not the caller's to release again: a second move of it is a use after move.
    let m = call_result(4, vec![reg_slot(4), mv_ref(11, 10)]);
    assert!(!m.is_empty(), "the moved argument cannot be used again: {m:?}");
}

/// #468 D2: the result of a call written into a variable carries a lease, so it owes the same release as a Clone into a
/// variable; without the registration it is rejected.
#[test]
fn d2_abi_a_call_result_in_a_variable_needs_its_registration() {
    has(&call_result(4, vec![]), "never registered");
}

#[test]
fn d1_abi_a_pending_clone_is_neither_overwritten_by_a_result_nor_carried_out_by_a_return() {
    // The clone in `_4` still waits for its registration: the call result would overwrite it (a lost lease).
    let e = env();
    let mut head = open_r1();
    head.push(clone_to(4));
    let mut b = lbody(&e, vec![head, close_r1()], vec![TermKind::Call { callee: "g".into(), args: vec![], hidden: vec![], dest: p(4), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }, TermKind::Return]);
    b.locals.push(local(e.handle, LocalKind::Temp));
    has(&messages(&e, &b), "overwritten by a call result before its release registration");
    // ... and a return with the obligation open is T1 as well (the existing contract, kept on the production path).
    let mut r = one(vec![(R0, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Root, target: ArenaTarget::Root, object: Operand::Const(Const::Int(0)), adaptive: false })), (R0, StmtKind::Ref(RefOp::Clone { dst: p(4), src: Operand::Copy(p(1)) })), (R0, StmtKind::Ref(RefOp::Drop(Operand::Move(p(1)))))]);
    r.abi.caller_parent = true;
    has(&lmsgs(&r), "still waiting for its release registration");
}

// ---- #468 D2: the obligation of a call result written into a variable ----

/// `before` runs, then `_4 = g(args)` (made in r1), then `after` and the closing steps. `_10` is a Clone temp of `_1`.
fn call_dest(before: Vec<(RegionId, StmtKind)>, args: Vec<Operand>, dest: u32, after: Vec<(RegionId, StmtKind)>) -> Vec<String> {
    let e = env();
    let mut head = open_r1();
    head.extend(before);
    let mut tail = after;
    tail.extend(close_r1());
    let mut b = lbody(&e, vec![head, tail], vec![TermKind::Call { callee: "g".into(), args, hidden: vec![], dest: p(dest), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }, TermKind::Return]);
    b.blocks[0].term.as_mut().unwrap().region = R1;
    b.locals.push(local(e.handle, LocalKind::Temp));
    b.locals.push(local(e.handle, LocalKind::Temp));
    messages(&e, &b)
}

#[test]
fn d2_call_result_obligation_is_released_once_whatever_the_owner_or_the_value() {
    // Unknown owner of the argument (`_4` itself has no carrier yet) and a possibly-`None` result: registered, clean.
    assert_eq!(call_dest(vec![], vec![], 4, vec![reg_slot(4)]), Vec::<String>::new());
    // Not registered: T1 at the end of the region, owner known or not.
    has(&call_dest(vec![], vec![], 4, vec![]), "never registered");
    has(&call_dest(vec![clone_to(10)], vec![Operand::Move(p(10))], 4, vec![]), "never registered");
    // Registered twice: a double cleanup.
    has(&call_dest(vec![], vec![], 4, vec![reg_slot(4), reg_slot(4)]), "registered for release twice");
}

#[test]
fn d2_a_call_result_into_a_slot_with_an_open_or_registered_obligation_does_not_lose_it() {
    // The destination still waits for the registration of an earlier clone: the result would overwrite it.
    has(&call_dest(vec![clone_to(4)], vec![], 4, vec![reg_slot(4)]), "overwritten by a call result before its release registration");
    // The destination is registered already: only `Store` may write it.
    has(&call_dest(vec![(R1, StmtKind::Assign(p(4), Rvalue::Use(Operand::Const(Const::None)))), reg_slot(4)], vec![], 4, vec![]), "overwritten by a call result without releasing");
}

#[test]
fn d2_a_call_result_aliasing_its_own_argument_keeps_one_obligation_for_the_new_value() {
    // `_4 = g(move_out _4)`: the argument is read before the result is written. The old value is consumed by the call, the new one
    // owes exactly one registration.
    let before = vec![(R1, StmtKind::Assign(p(4), Rvalue::Use(Operand::Const(Const::None)))), (R1, StmtKind::Ref(RefOp::MoveOut { dst: p(10), src: p(4) }))];
    assert_eq!(call_dest(before.clone(), vec![Operand::Move(p(10))], 4, vec![reg_slot(4)]), Vec::<String>::new());
    has(&call_dest(before.clone(), vec![Operand::Move(p(10))], 4, vec![]), "never registered");
    // The variable itself is not handed over (#541): it would still be released at the end of its region.
    has(&call_dest(before[..1].to_vec(), vec![Operand::Move(p(4))], 4, vec![reg_slot(4)]), "T1: a call takes over the lease of");
}

#[test]
fn d2_a_call_result_into_a_temp_is_released_by_handing_it_over() {
    // Into a Temp the obligation is the live-temporary protocol's: it must be consumed, e.g. stored.
    let store = (R1, StmtKind::Ref(RefOp::Store { slot: p(4), owner: ArenaTarget::Current, value: Operand::Move(p(11)), fresh: false, adaptive: false }));
    let init = vec![(R1, StmtKind::Assign(p(4), Rvalue::Use(Operand::Const(Const::None)))), reg_slot(4)];
    assert_eq!(call_dest(init.clone(), vec![], 11, vec![store]), Vec::<String>::new());
    has(&call_dest(init, vec![], 11, vec![]), "unconsumed Ref temporaries");
}

#[test]
fn d2_the_obligation_of_a_call_result_survives_the_join_of_branches() {
    let e = env();
    let call = |dest| TermKind::Call { callee: "g".into(), args: vec![], hidden: vec![], dest: p(dest), target: Some(BlockId(3)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
    let run = |register: bool| {
        let mut head = open_r1();
        head.push((R1, StmtKind::Assign(p(7), Rvalue::Use(Operand::Const(Const::Bool(true))))));
        let mut after = if register { vec![reg_slot(4)] } else { vec![] };
        after.extend(close_r1());
        let mut b = lbody(&e, vec![head, vec![], vec![], after], vec![TermKind::Switch { value: Operand::Copy(p(7)), cases: vec![(1, BlockId(2))], otherwise: BlockId(1) }, call(4), TermKind::Goto(BlockId(3)), TermKind::Return]);
        b.blocks[1].term.as_mut().unwrap().region = R1;
        b.locals.push(local(e.handle, LocalKind::Temp));
        b.locals.push(local(e.handle, LocalKind::Temp));
        messages(&e, &b)
    };
    // The call is on one branch only; the join keeps its obligation, so the registration after it is needed on that path.
    assert_eq!(run(true), Vec::<String>::new());
    has(&run(false), "never registered");
}

#[test]
fn d2_a_clone_into_a_registered_slot_loses_the_old_lease() {
    let init = vec![(R1, StmtKind::Assign(p(4), Rvalue::Use(Operand::Const(Const::None)))), reg_slot(4)];
    let mut v = init;
    v.push(clone_to(4));
    has(&flow(v), "overwritten by a Clone without releasing");
}

#[test]
fn d2_a_second_write_to_a_pending_variable_loses_the_first_lease() {
    // Review of #483: `pending` holds (local, owner), so two writes before the registration would leave one entry and the later
    // `RegisterDrop` would release only the second value.
    has(&flow(vec![clone_to(10), mv_ref(4, 10), clone_to(11), mv_ref(4, 11), reg_slot(4)]), "overwritten before its release registration");
    has(&flow(vec![clone_to(4), clone_to(10), mv_ref(4, 10), reg_slot(4)]), "overwritten before its release registration");
    has(&call_dest(vec![clone_to(10), mv_ref(4, 10)], vec![], 4, vec![reg_slot(4)]), "overwritten by a call result before its release registration");
}

#[test]
fn d2_a_call_result_in_a_variable_of_an_outer_region_needs_an_owner_that_outlives_it() {
    // Review of #483: the call is made in r1, the variable lives in r0: registering in r1 would release it too early.
    let e = env();
    let mut head = open_r1();
    head.push((R1, StmtKind::Assign(p(4), Rvalue::Use(Operand::Const(Const::None)))));
    let mut b = lbody(&e, vec![head, close_r1()], vec![TermKind::Call { callee: "g".into(), args: vec![], hidden: vec![], dest: p(4), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }, TermKind::Return]);
    b.blocks[0].term.as_mut().unwrap().region = R1;
    b.locals[4].region = R0;
    has(&messages(&e, &b), "can end before the variable's region");
}

// ---- #483 P1: a `Store` into a local `Ref` slot needs the slot's registration on EVERY path (`registered_all`, a must-fact) ----

const STORE_T1: &str = "whose release is not registered on every path";

fn none_into_4() -> (RegionId, StmtKind) {
    (R1, StmtKind::Assign(p(4), Rvalue::Use(Operand::Const(Const::None))))
}

fn store_value(src: u32) -> (RegionId, StmtKind) {
    (R1, store_into_4_value(src))
}

/// `flow` with the Ref slot `_4` and the temporaries `_10`/`_11` of the given reference type (`ArenaRef` or adaptive `Ref`).
fn typed_flow(adaptive: bool, mid: Vec<(RegionId, StmtKind)>) -> Vec<String> {
    let mut v = open_r1();
    v.extend(mid);
    v.extend(close_r1());
    let mut e = env();
    let ty = if adaptive { e.tcx.adap_ref(e.int) } else { e.handle };
    for (_, k) in v.iter_mut() {
        if let StmtKind::Ref(RefOp::Create { adaptive: a, .. } | RefOp::Store { adaptive: a, .. } | RefOp::Rehome { adaptive: a, .. }) = k {
            *a = adaptive;
        }
    }
    let mut b = lbody(&e, vec![v], vec![TermKind::Return]);
    b.locals[1].ty = ty;
    b.locals[4].ty = ty;
    b.locals.push(local(ty, LocalKind::Temp));
    b.locals.push(local(ty, LocalKind::Temp));
    messages(&e, &b)
}

#[test]
fn store_into_a_registered_ref_slot_is_clean() {
    for adaptive in [false, true] {
        let m = typed_flow(adaptive, vec![none_into_4(), reg_slot(4), clone_to(10), store_value(10)]);
        assert!(!m.iter().any(|m| m.contains(STORE_T1)), "adaptive={adaptive}: {m:?}");
        assert_eq!(m, Vec::<String>::new(), "adaptive={adaptive}");
    }
}

#[test]
fn store_into_an_unregistered_ref_slot_is_rejected() {
    for adaptive in [false, true] {
        // The slot was initialised with `None` and never registered.
        has(&typed_flow(adaptive, vec![none_into_4(), clone_to(10), store_value(10)]), STORE_T1);
        // Registered only AFTER the store: the store already left a lease behind with nothing to release it.
        has(&typed_flow(adaptive, vec![none_into_4(), clone_to(10), store_value(10), reg_slot(4)]), STORE_T1);
    }
}

#[test]
fn repeated_store_into_a_registered_slot_needs_no_second_registration() {
    for adaptive in [false, true] {
        let m = typed_flow(adaptive, vec![none_into_4(), reg_slot(4), clone_to(10), store_value(10), clone_to(11), store_value(11)]);
        assert_eq!(m, Vec::<String>::new(), "adaptive={adaptive}");
        // And the second registration that would "repair" it is the double release the existing check rejects.
        has(&typed_flow(adaptive, vec![none_into_4(), reg_slot(4), clone_to(10), store_value(10), reg_slot(4)]), "registered for release twice");
    }
}

/// head (`_4 = None`, branch) -> `a` / `b` -> join (clone, store, close).
fn store_after_join(a: Vec<(RegionId, StmtKind)>, b: Vec<(RegionId, StmtKind)>) -> Vec<String> {
    let e = env();
    let mut head = open_r1();
    head.extend([none_into_4(), (R1, StmtKind::Assign(p(7), Rvalue::Use(Operand::Const(Const::Bool(true)))))]);
    let mut join = vec![clone_to(10), store_value(10)];
    join.extend(close_r1());
    let mut body = lbody(&e, vec![head, a, b, join], vec![TermKind::Switch { value: Operand::Copy(p(7)), cases: vec![(1, BlockId(2))], otherwise: BlockId(1) }, TermKind::Goto(BlockId(3)), TermKind::Goto(BlockId(3)), TermKind::Return]);
    body.locals.push(local(e.handle, LocalKind::Temp));
    body.locals.push(local(e.handle, LocalKind::Temp));
    messages(&e, &body)
}

#[test]
fn store_requires_cleanup_on_every_incoming_path() {
    // Both paths register in the same arena: clean.
    assert_eq!(store_after_join(vec![reg_slot(4)], vec![reg_slot(4)]), Vec::<String>::new());
    // Only one path does: `registered` (may) says "registered", the must-fact says no.
    has(&store_after_join(vec![reg_slot(4)], vec![]), STORE_T1);
    has(&store_after_join(vec![], vec![reg_slot(4)]), STORE_T1);
    // The paths register in different arenas: `registered` keeps the right operand on conflict, so C2 refuses the join.
    let outer = (R1, StmtKind::RegisterDrop { arena: ArenaTarget::Region(R0), place: p(4), glue: DropGlue::RefSlot });
    has(&store_after_join(vec![reg_slot(4)], vec![outer]), "internal certificate error (C2)");
}

#[test]
fn store_after_region_reset_requires_current_registration() {
    // The slot is declared outside r1 (r0) would not be reset with it; here it lives in r1, so the reset releases its registration.
    let reset = (R1, StmtKind::RegionReset { region: R1, dst: Local(9) });
    let reg_again = reg_slot(4);
    // Registered, reset, stored without registering again: the earlier registration died with the reset.
    has(&typed_flow(false, vec![none_into_4(), reg_slot(4), reset.clone(), clone_to(10), store_value(10)]), STORE_T1);
    // Registered again after the reset: clean as far as the store is concerned.
    let m = typed_flow(false, vec![none_into_4(), reg_slot(4), reset, none_into_4(), reg_again, clone_to(10), store_value(10)]);
    assert!(!m.iter().any(|m| m.contains(STORE_T1)), "{m:?}");
}

#[test]
fn store_into_a_field_or_an_element_needs_no_slot_registration() {
    // The protocol of an object field (drop glue of the holder) is not the slot's: no `RegisterDrop` is demanded of it.
    let m = field_stores(&[true, false], true);
    assert_eq!(m, Vec::<String>::new());
}

// ---- #483 P2: `CallClosure` writes a result into a variable like `Call` does ----

fn closure_dest(args: Vec<Operand>, dest: u32, before: Vec<(RegionId, StmtKind)>, after: Vec<(RegionId, StmtKind)>, call_region: RegionId) -> Vec<String> {
    let e = env();
    let mut head = open_r1();
    head.extend(before);
    let mut tail = after;
    tail.extend(close_r1());
    let mut b = lbody(&e, vec![head, tail], vec![TermKind::CallClosure { callee: Operand::Copy(p(5)), args, hidden: vec![], dest: p(dest), target: Some(BlockId(1)) }, TermKind::Return]);
    b.blocks[0].term.as_mut().unwrap().region = call_region;
    b.locals.push(local(e.handle, LocalKind::Temp));
    b.locals.push(local(e.handle, LocalKind::Temp));
    lease_only(&b).into_iter().filter(|m| m.starts_with("T1:")).collect()
}

#[test]
fn d2_a_closure_result_in_a_variable_is_registered_or_it_is_t1() {
    assert_eq!(closure_dest(vec![], 4, vec![], vec![reg_slot(4)], R1), Vec::<String>::new());
    assert!(closure_dest(vec![], 4, vec![], vec![], R1).iter().any(|m| m.contains("never registered")));
    // A moved argument is the closure's, the result owes its own registration.
    assert_eq!(closure_dest(vec![Operand::Move(p(10))], 4, vec![clone_to(10)], vec![reg_slot(4)], R1), Vec::<String>::new());
}

#[test]
fn d2_a_closure_result_held_by_an_arena_that_ends_before_the_variable_is_t1() {
    // `_4` lives in r0, the call is made in r1: r1's registration would release it too early.
    let e = env();
    let mut head = open_r1();
    head.push(none_into_4());
    let mut b = lbody(&e, vec![head, close_r1()], vec![TermKind::CallClosure { callee: Operand::Copy(p(5)), args: vec![], hidden: vec![], dest: p(4), target: Some(BlockId(1)) }, TermKind::Return]);
    b.blocks[0].term.as_mut().unwrap().region = R1;
    b.locals[4].region = R0;
    let m: Vec<String> = lease_only(&b).into_iter().filter(|m| m.starts_with("T1:")).collect();
    assert!(m.iter().any(|m| m.contains("can end before the variable's region")), "{m:?}");
}

#[test]
fn d2_a_closure_result_in_a_temp_is_handed_to_a_legal_consumer() {
    let store = (R1, StmtKind::Ref(RefOp::Store { slot: p(4), owner: ArenaTarget::Current, value: Operand::Move(p(11)), fresh: false, adaptive: false }));
    let init = vec![none_into_4(), reg_slot(4)];
    assert_eq!(closure_dest(vec![], 11, init.clone(), vec![store], R1), Vec::<String>::new());
}

fn val_slot_store(register: bool) -> Vec<String> {
    let mut v = open_r1();
    v.push((R1, StmtKind::Assign(p(12), Rvalue::Use(Operand::Const(Const::None)))));
    if register {
        v.push((R1, StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: p(12), glue: DropGlue::RefSlot }));
    }
    v.extend([clone_to(10), (R1, StmtKind::Ref(RefOp::Store { slot: p(12), owner: ArenaTarget::Current, value: Operand::Move(p(10)), fresh: false, adaptive: false }))]);
    v.extend(close_r1());
    let e = env();
    let mut b = lbody(&e, vec![v], vec![TermKind::Return]);
    b.locals.push(local(e.handle, LocalKind::Temp));
    b.locals.push(local(e.handle, LocalKind::Temp));
    let mut slot = local(e.handle, LocalKind::Val);
    slot.region = R1;
    b.locals.push(slot);
    messages(&e, &b)
}

#[test]
fn store_into_an_unregistered_ref_val_is_rejected_like_a_var() {
    has(&val_slot_store(false), STORE_T1);
    assert!(!val_slot_store(true).iter().any(|m| m.contains(STORE_T1)), "{:?}", val_slot_store(true));
}

/// #483 review (OCR, HIGH): the builder never clones straight into a variable, it clones into a temporary and moves that, so the
/// Conf check of a `Clone` into a variable must also hold for `Clone -> Temp -> Move -> Var`. The target is scoped with parent r1;
/// `outside` clones and moves in r0 (outside `Scope(parent)`), `inside` in r1.
fn conf_through_a_temp(inside: bool, via_temp: bool) -> Vec<String> {
    let r = if inside { R1 } else { R0 };
    let mut v = vec![(R0, StmtKind::RegionEnter(R0)), (R0, StmtKind::RegionEnter(R1)), (R1, create_scoped(ArenaTarget::Current)), create_into(1, 2)];
    if !inside {
        v.push((R1, exit_r1()));
    }
    if via_temp {
        v.push((r, StmtKind::Ref(RefOp::Clone { dst: p(10), src: Operand::Copy(p(1)) })));
        v.push((r, StmtKind::Assign(p(4), Rvalue::Use(Operand::Move(p(10))))));
    } else {
        v.push((r, StmtKind::Ref(RefOp::Clone { dst: p(4), src: Operand::Copy(p(1)) })));
    }
    if inside {
        v.push((R1, exit_r1()));
    }
    v.push((R0, StmtKind::RegionExit(R0)));
    let e = env();
    let mut b = lbody(&e, vec![v], vec![TermKind::Return]);
    b.locals.push(local(e.handle, LocalKind::Temp));
    lease_only(&b).into_iter().filter(|m| m.contains("Conf: Clone")).collect()
}

#[test]
fn a_clone_moved_through_a_temp_obeys_conf_like_the_direct_clone() {
    // Outside Scope(parent): rejected on both shapes.
    assert!(!conf_through_a_temp(false, false).is_empty());
    assert!(!conf_through_a_temp(false, true).is_empty(), "the builder's shape must be checked too");
    // Inside: accepted on both.
    assert_eq!(conf_through_a_temp(true, false), Vec::<String>::new());
    assert_eq!(conf_through_a_temp(true, true), Vec::<String>::new());
}


#[test]
fn store_into_a_slot_registered_in_another_arena_than_its_own_is_rejected() {
    // Review of #483: `_4` lives in r1. Registered in the outer r0 it is released after the variable's region: rejected at the
    // store, `Ref` and `ArenaRef`; registered in its own arena it is clean.
    let outer = (R1, StmtKind::RegisterDrop { arena: ArenaTarget::Region(R0), place: p(4), glue: DropGlue::RefSlot });
    for adaptive in [false, true] {
        has(&typed_flow(adaptive, vec![none_into_4(), outer.clone(), clone_to(10), store_value(10)]), "not in the arena of the slot's own region");
    }
    let m = typed_flow(false, vec![none_into_4(), reg_slot(4), clone_to(10), store_value(10)]);
    assert!(!m.iter().any(|m| m.contains("own region")), "{m:?}");
    // The other way round: the slot lives in r0 and is registered in the inner r1, which releases it while it is still alive.
    let e = env();
    let mut v = vec![(R0, StmtKind::RegionEnter(R0)), (R0, none_into_4().1), (R0, StmtKind::RegionEnter(R1))];
    v.push((R1, StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Root, target: ArenaTarget::Root, object: Operand::Const(Const::Int(0)), adaptive: false })));
    v.extend([reg_slot(4), clone_to(10), store_value(10)]);
    v.extend(close_r1());
    let mut b = lbody(&e, vec![v], vec![TermKind::Return]);
    b.locals[4].region = R0;
    b.locals.push(local(e.handle, LocalKind::Temp));
    b.locals.push(local(e.handle, LocalKind::Temp));
    has(&lease_only(&b).into_iter().collect::<Vec<_>>(), "not in the arena of the slot's own region");
}

#[test]
fn d2_a_closure_result_moved_into_a_variable_is_not_judged_as_a_clone_by_its_unknown_targets() {
    // Review of #483: the result of a call has unknown targets (`AnyScoped`, expanded to every scoped arena of the body). A scoped
    // arena made in an inner block that has nothing to do with it must not give `Conf: Clone` when the result is bound in r0. A lease
    // that WAS cloned is still checked (`a_clone_moved_through_a_temp_obeys_conf_like_the_direct_clone`).
    let e = env();
    let head = vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(ArenaTarget::Current)),
        (R1, exit_r1()),
    ];
    let tail = vec![(R0, StmtKind::Assign(p(4), Rvalue::Use(Operand::Move(p(10))))), (R0, StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: p(4), glue: DropGlue::RefSlot }), (R0, StmtKind::RegionExit(R0))];
    let mut b = lbody(&e, vec![head, tail], vec![TermKind::CallClosure { callee: Operand::Copy(p(5)), args: vec![], hidden: vec![], dest: p(10), target: Some(BlockId(1)) }, TermKind::Return]);
    b.blocks[0].term.as_mut().unwrap().region = R0;
    b.locals[4].region = R0;
    b.locals.push(local(e.handle, LocalKind::Temp));
    let m: Vec<String> = lease_only(&b);
    assert!(!m.iter().any(|m| m.contains("Conf:")), "{m:?}");
}

#[test]
fn a_clone_moved_through_two_temps_is_still_judged_as_a_clone() {
    // The provenance (`Lease::cloned`) follows the value through every temporary, not only the first.
    let e = env();
    let v = vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(ArenaTarget::Current)),
        create_into(1, 2),
        (R1, exit_r1()),
        (R0, StmtKind::Ref(RefOp::Clone { dst: p(10), src: Operand::Copy(p(1)) })),
        (R0, StmtKind::Assign(p(11), Rvalue::Use(Operand::Move(p(10))))),
        (R0, StmtKind::Assign(p(4), Rvalue::Use(Operand::Move(p(11))))),
        (R0, StmtKind::RegionExit(R0)),
    ];
    let mut b = lbody(&e, vec![v], vec![TermKind::Return]);
    b.locals.push(local(e.handle, LocalKind::Temp));
    b.locals.push(local(e.handle, LocalKind::Temp));
    has(&lease_only(&b), "Conf: Clone");
}

// ---- #483 round 5: the clone-origin targets are kept apart from the other targets of a temporary, also across joins ----

/// Body: r0; a scoped arena `_2` with parent r1 and a lease `_1` into it (the BAD clone source: cloned in r0 it is outside
/// `Scope(parent)`); a lease `_12` into the root (the GOOD source); a switch to two paths `a` / `b` that write the shared temporary
/// `_10` (and may use `_11`); the join moves `_10` into `_4` (in r0), registers it and ends r0. `b_term` ends the second path.
fn round5(a: Vec<(RegionId, StmtKind)>, b: Vec<(RegionId, StmtKind)>, b_term: Option<TermKind>) -> Vec<String> {
    let e = env();
    let head = vec![
        (R0, StmtKind::RegionEnter(R0)),
        (R0, StmtKind::RegionEnter(R1)),
        (R1, create_scoped(ArenaTarget::Current)),
        create_into(1, 2),
        (R1, exit_r1()),
        (R0, StmtKind::Ref(RefOp::Create { dst: p(12), source: ArenaTarget::Root, target: ArenaTarget::Root, object: Operand::Const(Const::Int(0)), adaptive: false })),
        (R0, StmtKind::Assign(p(7), Rvalue::Use(Operand::Const(Const::Bool(true))))),
        (R0, StmtKind::Assign(p(4), Rvalue::Use(Operand::Const(Const::None)))),
    ];
    let join = vec![(R0, StmtKind::Assign(p(4), Rvalue::Use(Operand::Move(p(10))))), (R0, StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: p(4), glue: DropGlue::RefSlot }), (R0, StmtKind::RegionExit(R0))];
    let b_term = b_term.unwrap_or(TermKind::Goto(BlockId(3)));
    let mut body = lbody(&e, vec![head, a, b, join], vec![TermKind::Switch { value: Operand::Copy(p(7)), cases: vec![(1, BlockId(1))], otherwise: BlockId(2) }, TermKind::Goto(BlockId(3)), b_term, TermKind::Return]);
    body.blocks[2].term.as_mut().unwrap().region = R0;
    body.locals[4].region = R0;
    for _ in 0..3 {
        body.locals.push(local(e.handle, LocalKind::Temp));
    }
    lease_only(&body)
}

fn clone_of(src: u32, dst: u32) -> (RegionId, StmtKind) {
    (R0, StmtKind::Ref(RefOp::Clone { dst: p(dst), src: Operand::Copy(p(src)) }))
}

fn move_to(dst: u32, src: u32) -> (RegionId, StmtKind) {
    (R0, StmtKind::Assign(p(dst), Rvalue::Use(Operand::Move(p(src)))))
}

fn closure_into_10() -> Option<TermKind> {
    Some(TermKind::CallClosure { callee: Operand::Copy(p(5)), args: vec![], hidden: vec![], dest: p(10), target: Some(BlockId(3)) })
}

fn call_into_10() -> Option<TermKind> {
    Some(TermKind::Call { callee: "g".into(), args: vec![], hidden: vec![], dest: p(10), target: Some(BlockId(3)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() })
}

fn conf_clone(m: &[String]) -> bool {
    m.iter().any(|m| m.contains("Conf: Clone"))
}

#[test]
fn clone_and_call_closure_join_preserves_target_correlation() {
    // One path clones a lease into the root, the other writes a closure result (unknown targets): the independent scoped arena
    // of the body must not be charged to the clone.
    let m = round5(vec![clone_of(12, 10)], vec![], closure_into_10());
    assert!(!conf_clone(&m), "{m:?}");
}

#[test]
fn clone_and_call_join_preserves_target_correlation() {
    let m = round5(vec![clone_of(12, 10)], vec![], call_into_10());
    assert!(!conf_clone(&m), "{m:?}");
}

#[test]
fn invalid_clone_is_not_hidden_by_a_call_result_at_join() {
    // The clone of the lease into the scoped arena, made in r0 (outside `Scope(parent r1)`), stays rejected whatever the other path does.
    assert!(conf_clone(&round5(vec![clone_of(1, 10)], vec![], closure_into_10())));
    assert!(conf_clone(&round5(vec![clone_of(1, 10)], vec![], call_into_10())));
}

#[test]
fn unknown_clone_target_is_not_discarded_at_join() {
    // `_11` is a Ref nothing ever assigned: its targets are unknown (`AnyScoped`), and a clone of it keeps the conservative check.
    let m = round5(vec![clone_of(11, 10)], vec![], closure_into_10());
    assert!(conf_clone(&m), "{m:?}");
    assert!(conf_clone(&round5(vec![clone_of(11, 10)], vec![clone_of(12, 10)], None)));
}

#[test]
fn clone_target_correlation_survives_multiple_moves() {
    // Good clone through two extra temporaries, joined with a call result: clean. Bad clone through them: still rejected.
    let hop = |src| vec![clone_of(src, 11), move_to(10, 11)];
    assert!(!conf_clone(&round5(hop(12), vec![], closure_into_10())));
    assert!(conf_clone(&round5(hop(1), vec![], closure_into_10())));
    let two = |src| vec![clone_of(src, 10), move_to(11, 10), move_to(10, 11)];
    assert!(!conf_clone(&round5(two(12), vec![], call_into_10())));
    assert!(conf_clone(&round5(two(1), vec![], call_into_10())));
}

#[test]
fn a_redefined_temp_does_not_keep_the_origin_of_its_previous_value() {
    // `_10` holds a bad clone, then a call result overwrites it before the move: nothing of the clone is left to judge.
    let m = round5(vec![], vec![clone_of(1, 10)], closure_into_10());
    assert!(!conf_clone(&m), "{m:?}");
    // Redefined by a statement that is not a clone (a new lease into the root): nothing of the bad clone is left.
    let fresh = (R0, StmtKind::Ref(RefOp::Create { dst: p(10), source: ArenaTarget::Root, target: ArenaTarget::Root, object: Operand::Const(Const::Int(0)), adaptive: false }));
    assert!(!conf_clone(&round5(vec![clone_of(1, 10), fresh], vec![], None)));
    // A clone redefined by another clone: the last one is the one that is judged, the first leaves nothing behind.
    assert!(!conf_clone(&round5(vec![clone_of(1, 10), clone_of(12, 10)], vec![clone_of(12, 10)], None)));
    assert!(conf_clone(&round5(vec![clone_of(12, 10), clone_of(1, 10)], vec![clone_of(12, 10)], None)));
}

#[test]
fn a_join_of_two_clones_with_different_targets_keeps_both() {
    // Union: a good and a bad clone give the bad target to the join; two good clones stay clean.
    assert!(conf_clone(&round5(vec![clone_of(12, 10)], vec![clone_of(1, 10)], None)));
    assert!(conf_clone(&round5(vec![clone_of(1, 10)], vec![clone_of(12, 10)], None)));
    assert!(!conf_clone(&round5(vec![clone_of(12, 10)], vec![clone_of(12, 10)], None)));
}

/// #530, preservation (RFC 0008 §17.1): every operation that copies, moves or hands on a value compares the two types. Each pair is the
/// same operation with an array of `ArenaRef` where one of `Ref` belongs, and with matching types.
#[test]
fn every_flow_of_a_value_that_holds_references_keeps_its_type() {
    let mut tcx = crate::frontend::check("fun main() {\n var v = SegVec::<i32>()\n v.push(1)\n}\n").tcx;
    let (int, unit, boolean) = (tcx.prim_id(Prim::I32), tcx.prim_id(Prim::Unit), tcx.prim_id(Prim::Bool));
    let (adap, plain) = (tcx.adap_ref(int), tcx.arena_ref(int));
    let (want, other) = (tcx.array(adap, 2), tcx.array(plain, 2));
    let mut types = vec![];
    for t in [want, other] {
        types.extend([t, tcx.adap_ref(t), tcx.buf_of(t), tcx.segbuf_of(t), tcx.ref_to(t), tcx.func(vec![t], int), tcx.func(vec![], t)]);
    }
    types.extend([adap, plain, int]);
    let e = Env { handle: plain, tcx, int, unit, boolean };
    // Locals 3.. are temporaries of `types`: 3..=9 for the array of `Ref`, 10..=16 for the array of `ArenaRef`, then the two handles.
    let (w, o) = (|k: u32| p(3 + k), |k: u32| p(10 + k));
    let of = |kind: StmtKind, t: TermKind| {
        let mut b = body(&e, vec![], t);
        b.locals.extend(types.iter().map(|t| local(*t, LocalKind::Temp)));
        b.blocks[0].stmts.push(stmt(kind));
        b.blocks.push(Block { stmts: vec![], term: term(TermKind::Return) });
        b
    };
    // `g(x: [Ref; 2]): i32`, as the callee and as a closure body with one capture.
    let mut g = body(&e, vec![], TermKind::Return);
    g.name = "g".into();
    g.locals[1] = local(want, LocalKind::Arg);
    let sums = super::Summaries::of([&g], &e.tcx);
    let copy = |p: Place| Operand::Copy(p);
    let zero = || Operand::Const(Const::Int(0));
    let intrinsic = |op, dst: Option<Place>, args: Vec<Operand>, arena: Option<ArenaTarget>| StmtKind::Intrinsic { dst, op, args, arena };
    let current = || Some(ArenaTarget::Current);
    let closure = |captures: Vec<Operand>, dst: Place| StmtKind::Assign(dst, Rvalue::Closure { function: "g".into(), owned_refs: vec![false; captures.len()], modes: vec![crate::hir::CaptureMode::ByValue; captures.len()], captures, arena: ArenaTarget::Current });
    let observe = |value: Place| StmtKind::Observe { obs: Local(2), object: w(0).local, absent: Local(2), value: copy(value) };
    type Make<'a> = Box<dyn Fn(&dyn Fn(u32) -> Place) -> StmtKind + 'a>;
    let stmts: Vec<(&str, Make)> = vec![
        ("Assign", Box::new(|s| StmtKind::Assign(w(0), Rvalue::Use(copy(s(0)))))),
        ("Assign", Box::new(|s| StmtKind::Assign(w(5), Rvalue::Use(copy(s(5)))))),
        ("Move", Box::new(|s| StmtKind::Move { dst: w(0), src: s(0) })),
        ("Borrow", Box::new(|s| StmtKind::Borrow { dst: w(4), src: s(0), rw: false })),
        ("CopyInto", Box::new(|s| StmtKind::CopyInto { dst: w(0), src: s(0), arena: ArenaTarget::Current })),
        ("Promote", Box::new(|s| StmtKind::Promote { dst: w(0), src: s(0), arena: ArenaTarget::Current })),
        ("Slice", Box::new(|s| StmtKind::Assign(w(0), Rvalue::Slice { base: copy(s(0)), lo: zero(), hi: zero() }))),
        ("Observe", Box::new(|s| observe(s(1)))),
        ("Create", Box::new(|s| StmtKind::Ref(RefOp::Create { dst: w(1), source: ArenaTarget::Current, target: ArenaTarget::Root, object: copy(s(0)), adaptive: true }))),
        ("Rehome target", Box::new(|s| StmtKind::Ref(RefOp::Rehome { dst: w(1), owner: ArenaTarget::Current, value: copy(s(1)), adaptive: true, keep: false }))),
        ("slot read", Box::new(|s| intrinsic(IntrinsicOp::SlotLoad, Some(w(0)), vec![copy(s(2)), zero()], None))),
        ("slot read", Box::new(|s| intrinsic(IntrinsicOp::SlotTake, Some(w(0)), vec![copy(s(3)), zero()], None))),
        ("slot read", Box::new(|s| intrinsic(IntrinsicOp::SlotViewRw, Some(w(4)), vec![copy(w(0)), copy(s(2)), zero()], None))),
        ("SlotStore", Box::new(|s| intrinsic(IntrinsicOp::SlotStore, None, vec![copy(w(2)), zero(), copy(s(0))], current()))),
        ("buffer grow", Box::new(|s| intrinsic(IntrinsicOp::BufGrow, Some(w(2)), vec![copy(s(2)), zero()], current()))),
        ("buffer grow", Box::new(|s| intrinsic(IntrinsicOp::SegGrow, Some(w(3)), vec![copy(s(3))], current()))),
        ("closure capture", Box::new(|s| closure(vec![copy(s(0))], p(1)))),
        ("closure parameter", Box::new(|s| closure(vec![], s(5)))),
    ];
    let rejected = |b: &Body, what: &str| verify_with(b, &e.tcx, &sums).iter().any(|m| m.message.starts_with(&format!("T1: {what}: ")));
    for (what, make) in &stmts {
        assert!(rejected(&of(make(&o), TermKind::Goto(BlockId(1))), what), "{what}: {:?}", verify_with(&of(make(&o), TermKind::Goto(BlockId(1))), &e.tcx, &sums));
        assert!(!rejected(&of(make(&w), TermKind::Goto(BlockId(1))), what), "{what}: matching types");
    }
    let handle = |v: u32| StmtKind::Ref(RefOp::Store { slot: p(17), owner: ArenaTarget::Current, value: copy(p(v)), fresh: false, adaptive: true });
    assert!(rejected(&of(handle(18), TermKind::Return), "Store") && !rejected(&of(handle(17), TermKind::Return), "Store"));
    // A length is no handle, and a closure has as many parameters as its body has beyond its captures.
    assert!(rejected(&of(StmtKind::Assign(p(17), Rvalue::Len(w(0))), TermKind::Return), "Assign") && !rejected(&of(StmtKind::Assign(p(19), Rvalue::Len(w(0))), TermKind::Return), "Assign"));
    assert!(rejected(&of(closure(vec![], w(6)), TermKind::Return), "closure with a wrong number of parameters"));
    assert!(rejected(&of(closure(vec![copy(w(0))], w(6)), TermKind::Return), "closure result"));

    let call = |args: Vec<Operand>, dest: Place| TermKind::Call { callee: "g".into(), args, hidden: vec![], dest, target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
    let indirect = |callee: Place, args: Vec<Operand>, dest: Place| TermKind::CallClosure { callee: copy(callee), args, hidden: vec![], dest, target: Some(BlockId(1)) };
    let bind = |from: Place| TermKind::Match { scrutinee: from.clone(), arms: vec![MirArm { pat: MirPat::Bind, bindings: vec![(w(4).local, from)], target: BlockId(1) }] };
    for (what, bad, good) in [
        ("match binding", bind(o(0)), bind(w(0))),
        ("call argument", call(vec![copy(o(0))], p(19)), call(vec![copy(w(0))], p(19))),
        ("call result", call(vec![copy(w(0))], p(17)), call(vec![copy(w(0))], p(19))),
        ("call with a wrong number of arguments", call(vec![], p(19)), call(vec![copy(w(0))], p(19))),
        ("call argument", indirect(w(5), vec![copy(o(0))], p(19)), indirect(w(5), vec![copy(w(0))], p(19))),
        ("call result", indirect(w(6), vec![], o(0)), indirect(w(6), vec![], w(0))),
        ("call with a wrong number of arguments", indirect(w(5), vec![], p(19)), indirect(w(5), vec![copy(w(0))], p(19))),
        ("closure callee", indirect(p(19), vec![], p(19)), indirect(w(6), vec![], w(0))),
    ] {
        assert!(rejected(&of(StmtKind::CollectionSafepoint, bad), what), "{what}");
        assert!(!rejected(&of(StmtKind::CollectionSafepoint, good), what), "{what}: matching types");
    }
}

/// Every concrete type of a set, alone and one level inside every constructor, against every other: the comparison of the flows and the unifier of
/// the type checker answer the same, in both directions. What differs on purpose is named at the end.
#[test]
fn the_flows_compare_types_as_the_type_checker_does() {
    use super::verify::{compatible, Agreed};
    use crate::ty::{ClosureKind, ParamIdx, TyData};
    let mut t = crate::frontend::check("class Cell<T> { value: T }\nclass Box<T> { value: T }\nenum Slot<T> { Empty, Held(value: T) }\nenum Pair<T> { Empty, Held(value: T) }\nclass N { id: i32 }\nfun f(a: Cell<i32>, b: Box<i32>, c: Slot<i32>, d: Pair<i32>, n: N) {}\nfun main() {}\n").tcx;
    let def = |t: &TyCtx, name: &str| t.def_named(name).unwrap_or_else(|| panic!("no {name}"));
    let (cell, boxed, slot, pair, n) = (def(&t, "Cell"), def(&t, "Box"), def(&t, "Slot"), def(&t, "Pair"), def(&t, "N"));
    let (int, boolean, unit) = (t.prim_id(Prim::I32), t.prim_id(Prim::Bool), t.prim_id(Prim::Unit));
    let object = t.class(n, vec![]);
    let (adap, plain) = (t.adap_ref(object), t.arena_ref(object));
    let mut types = vec![int, boolean, unit, t.string(false), object, adap, plain];
    let kinds = [ClosureKind::Fn, ClosureKind::FnMut, ClosureKind::FnOnce];
    for kind in kinds {
        types.extend([t.func_of(kind, vec![], int), t.func_of(kind, vec![adap], int), t.func_of(kind, vec![plain], int), t.func_of(kind, vec![adap], boolean), t.func_of(kind, vec![adap, adap], int)]);
        // Two expressions of one signature, one with a capture, and one in a generic function: the same closure with other captures.
        types.extend([t.closure(vec![], int, kind, false, vec![]), t.closure(vec![], int, kind, false, vec![adap]), t.closure(vec![adap], int, kind, true, vec![])]);
        let param = t.param(ParamIdx(0));
        let generic = t.closure(vec![], int, kind, false, vec![param]);
        types.extend([adap, plain].map(|x| crate::ty::subst(&mut t, generic, &[x]).unwrap()));
    }
    let mut all = types.clone();
    for x in types {
        all.extend([t.class(cell, vec![x]), t.class(boxed, vec![x]), t.enum_ty(slot, vec![x]), t.enum_ty(pair, vec![x]), t.array(x, 2), t.array(x, 3), t.ref_to_flag(x, false), t.ref_to_flag(x, true), t.func_of(ClosureKind::Fn, vec![x], int), t.func_of(ClosureKind::Fn, vec![], x)]);
        all.extend([t.add(TyData::ArenaRef(x)), t.add(TyData::AdapRef(x))]);
    }
    // No wildcard: a new constructor has to be put on one of the sides, and into the set above if MIR may hold it.
    let concrete = |x: &TyData| match x {
        TyData::Prim(_) | TyData::String | TyData::Class(..) | TyData::Enum(..) | TyData::Array { .. } | TyData::Func { .. } | TyData::Closure { .. } | TyData::Ref(..) | TyData::ArenaRef(_) | TyData::AdapRef(_) => true,
        TyData::Param(_) | TyData::Projection(..) | TyData::Infer(_) | TyData::Error => false,
    };
    assert!(all.iter().all(|x| concrete(t.data(*x))));
    let mut infer = crate::infer::InferCtxt::default();
    let (mut asked, mut fit) = (0, 0);
    for (i, &a) in all.iter().enumerate() {
        for &b in &all[i..] {
            let want = infer.unify(&mut t, a, b).is_ok();
            let got = [(a, b), (b, a)].map(|(a, b)| compatible(&t, a, b, &mut Agreed::new()));
            assert_eq!(got, [want; 2], "{} and {}", t.display(a), t.display(b));
            (asked, fit) = (asked + 1, fit + usize::from(want && a != b));
        }
    }
    assert!(asked > 50_000 && fit > 200, "{asked} pairs, {fit} of two types fit");
    // Not an equality: both fit the function type, and not each other.
    let (f, g) = (t.closure(vec![], int, ClosureKind::Fn, false, vec![]), t.closure(vec![], int, ClosureKind::Fn, false, vec![]));
    let function = t.func_of(ClosureKind::Fn, vec![], int);
    let ask = |t: &TyCtx, a, b| compatible(t, a, b, &mut Agreed::new());
    assert!(ask(&t, f, function) && ask(&t, function, g) && !ask(&t, f, g));
    // The unifier lets a type that has a diagnostic pass, to report it once. MIR has no such type, so here it fits only itself.
    let error = t.error();
    assert!(infer.unify(&mut t, error, int).is_ok() && !ask(&t, error, int) && ask(&t, error, error));
    // A type parameter that monomorphization left over is only itself too.
    let left = t.param(ParamIdx(3));
    assert!(!ask(&t, left, int) && !ask(&t, int, left));
}

/// The same at the level of the verifier: a value of one type put into a variable of the other, by an assignment, by a call and into a capture. Each row
/// loses one thing a type says, inside another type, where nothing else would notice it.
#[test]
fn a_flow_between_types_that_differ_inside_is_refused() {
    use crate::ty::ClosureKind::{self, Fn, FnMut, FnOnce};
    let mut t = crate::frontend::check("class Cell<T> { value: T }\nclass Box<T> { value: T }\nenum Slot<T> { Empty, Held(value: T) }\nenum Pair<T> { Empty, Held(value: T) }\nfun f(a: Cell<i32>, b: Box<i32>, c: Slot<i32>, d: Pair<i32>) {}\nfun main() {}\n").tcx;
    let (int, unit, boolean) = (t.prim_id(Prim::I32), t.prim_id(Prim::Unit), t.prim_id(Prim::Bool));
    let [cell, boxed, slot, pair] = ["Cell", "Box", "Slot", "Pair"].map(|n| t.def_named(n).unwrap());
    let (adap, plain) = (t.adap_ref(int), t.arena_ref(int));
    let func = |t: &mut TyCtx, k: ClosureKind| t.func_of(k, vec![], int);
    let [f, f_mut, f_once] = [Fn, FnMut, FnOnce].map(|k| func(&mut t, k));
    let [c, other, c_mut, c_once] = [Fn, Fn, FnMut, FnOnce].map(|k| t.closure(vec![], int, k, false, vec![]));
    let param = t.param(crate::ty::ParamIdx(0));
    let generic = t.closure(vec![], int, Fn, false, vec![param]);
    let [holds_adap, holds_plain] = [adap, plain].map(|x| crate::ty::subst(&mut t, generic, &[x]).unwrap());
    let taking = |t: &mut TyCtx, x| t.func(vec![x], int);
    let giving = |t: &mut TyCtx, x| t.func(vec![], x);
    let (shared, editable) = (t.ref_to_flag(adap, false), t.ref_to_flag(adap, true));
    let mut rows: Vec<(&str, TyId, TyId, bool)> = vec![
        ("Fn and FnMut", f, f_mut, false), ("Fn and FnOnce", f, f_once, false), ("FnMut and FnOnce", f_mut, f_once, false),
        ("a closure and its kind", c, f, true), ("a closure and a kind that asks for less", c, f_once, true),
        ("an FnMut closure for Fn", c_mut, f, false), ("an FnOnce closure for FnMut", c_once, f_mut, false), ("an FnOnce closure for FnOnce", c_once, f_once, true),
        ("two closures of one signature", c, other, false), ("one closure with other captures", holds_adap, holds_plain, false),
        ("the flag of a borrow", shared, editable, false), ("Ref and ArenaRef", adap, plain, false),
        ("lengths", t.array(adap, 2), t.array(adap, 3), false), ("elements", t.array(adap, 2), t.array(plain, 2), false),
        ("two classes", t.class(cell, vec![adap]), t.class(boxed, vec![adap]), false), ("a class and its argument", t.class(cell, vec![adap]), t.class(cell, vec![plain]), false),
        ("two enums", t.enum_ty(slot, vec![adap]), t.enum_ty(pair, vec![adap]), false), ("an enum and its argument", t.enum_ty(slot, vec![adap]), t.enum_ty(slot, vec![plain]), false),
        ("a class and an enum", t.class(cell, vec![adap]), t.enum_ty(slot, vec![adap]), false),
    ];
    for (what, a, b) in [("a parameter", adap, plain), ("the flag of a borrowed parameter", shared, editable), ("the kind of a parameter", f, f_mut)] {
        rows.push((what, taking(&mut t, a), taking(&mut t, b), false));
    }
    for (what, a, b) in [("a result", adap, plain), ("a result of another type", adap, boolean), ("the kind of a result", f, f_mut)] {
        rows.push((what, giving(&mut t, a), giving(&mut t, b), false));
    }
    let two = t.func(vec![adap, adap], int);
    rows.push(("the number of parameters", taking(&mut t, adap), two, false));
    // Alone, as a type argument, and three levels down. A borrow at the outermost level is the value it borrows, so its row starts one level down.
    let mut asked = vec![];
    for (what, a, b, fits) in rows {
        let mut inside = |x: TyId| { let x = t.class(cell, vec![x]); let y = t.array(x, 2); [x, t.enum_ty(slot, vec![y])] };
        let ([a1, a3], [b1, b3]) = (inside(a), inside(b));
        asked.extend([(what, a1, b1, fits), (what, a3, b3, fits)]);
        if what != "the flag of a borrow" { asked.push((what, a, b, fits)) }
    }
    let e = Env { handle: plain, tcx: t, int, unit, boolean };
    for (what, a, b, fits) in asked {
        for (a, b) in [(a, b), (b, a)] {
            let mut g = body(&e, vec![], TermKind::Return);
            g.name = "g".into();
            g.locals[1] = local(b, LocalKind::Arg);
            let sums = super::Summaries::of([&g], &e.tcx);
            let make = |s: Vec<StmtKind>, end: TermKind| {
                let mut m = body(&e, s, end);
                m.locals.extend([local(a, LocalKind::Temp), local(b, LocalKind::Temp), local(f, LocalKind::Temp)]);
                m.blocks.push(Block { stmts: vec![], term: term(TermKind::Return) });
                m
            };
            let value = || Operand::Copy(p(3));
            let call = TermKind::Call { callee: "g".into(), args: vec![value()], hidden: vec![], dest: p(1), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
            let capture = StmtKind::Assign(p(5), Rvalue::Closure { function: "g".into(), owned_refs: vec![false], modes: vec![crate::hir::CaptureMode::ByValue], captures: vec![value()], arena: ArenaTarget::Current });
            for (how, m) in [("Assign", make(vec![StmtKind::Assign(p(4), Rvalue::Use(value()))], TermKind::Return)), ("call argument", make(vec![], call)), ("closure capture", make(vec![capture], TermKind::Return))] {
                let words = format!("T1: {how}: a value of `{}` flows into `{}`", e.tcx.display(a), e.tcx.display(b));
                let found = verify_with(&m, &e.tcx, &sums);
                assert_eq!(!found.iter().any(|m| m.message.starts_with(&words)), fits, "{what}, {how}: {words}: {found:?}");
            }
        }
    }
}

#[test]
fn read_only_captures_scales_linearly_and_handles_all_cases() {
    use crate::hir::CaptureMode;
    let e = env();
    let mk_closure = |name: &str, n_caps: usize, n_extra_args: usize, body_stmts: Vec<StmtKind>, env_modes: Vec<CaptureMode>| {
        let mut locals = vec![local(e.int, LocalKind::Return)];
        for _ in 0..(n_caps + n_extra_args) {
            locals.push(local(e.int, LocalKind::Arg));
        }
        let temp_local = Local(locals.len() as u32);
        locals.push(local(e.int, LocalKind::Temp));
        (
            Body {
                name: name.into(),
                locals,
                blocks: vec![Block { stmts: body_stmts.into_iter().map(stmt).collect(), term: term(TermKind::Return) }],
                regions: vec![RegionInfo { parent: None, site: RegionSite::Block, arena: 0 }],
                abi: CallAbi::default(),
                ret: Local(0),
                classes: Default::default(),
                env_modes,
                openings: Vec::new(),
            },
            temp_local,
        )
    };
    let mk_caller = |callee: &str, n_caps: usize, modes: Vec<CaptureMode>| {
        let mut locals = vec![local(e.int, LocalKind::Return), local(e.handle, LocalKind::Temp)];
        let mut caps = Vec::with_capacity(n_caps);
        for _ in 0..n_caps {
            let l = Local(locals.len() as u32);
            locals.push(local(e.int, LocalKind::Val));
            caps.push(Operand::Copy(p(l.0)));
        }
        Body {
            name: "main".into(),
            locals,
            blocks: vec![Block {
                stmts: vec![stmt(StmtKind::Assign(p(1), Rvalue::Closure { function: callee.into(), captures: caps, modes, owned_refs: vec![false; n_caps], arena: ArenaTarget::Current }))],
                term: term(TermKind::Return),
            }],
            regions: vec![RegionInfo { parent: None, site: RegionSite::Block, arena: 0 }],
            abi: CallAbi::default(),
            ret: Local(0),
            classes: Default::default(),
            env_modes: Vec::new(),
            openings: Vec::new(),
        }
    };
    let measure = |bodies: &[Body]| {
        crate::mir::reset_work();
        let sums = crate::mir::Summaries::of(bodies, &e.tcx);
        for b in bodies {
            let _ = verify_with(b, &e.tcx, &sums);
        }
        (sums, crate::mir::work())
    };

    // #1: N captures and N statements, all read-only.
    let w1 = |n: usize| {
        let modes = vec![CaptureMode::InPlace; n];
        let mut stmts = Vec::with_capacity(n);
        let tmp = (n + 1) as u32;
        for i in 0..n {
            stmts.push(StmtKind::Assign(p(tmp), Rvalue::Use(Operand::Copy(p((i + 1) as u32)))));
        }
        let (clo, _) = mk_closure("clo", n, 0, stmts, modes.clone());
        let caller = mk_caller("clo", n, modes);
        let (sums, w) = measure(&[caller, clo]);
        assert_eq!(sums.capture_read_only("clo", 0), Some(true));
        assert_eq!(sums.capture_read_only("clo", n - 1), Some(true));
        w
    };
    let (w1_100, w1_1000, w1_10000) = (w1(100), w1(1000), w1(10000));
    assert!(w1_10000.capture_ro_index_init <= w1_1000.capture_ro_index_init * 12, "w1 index_init: {w1_100:?} {w1_1000:?} {w1_10000:?}");
    assert!(w1_10000.capture_ro_stmts <= w1_1000.capture_ro_stmts * 12, "w1 stmts: {w1_100:?} {w1_1000:?} {w1_10000:?}");
    assert!(w1_10000.capture_ro_ops <= w1_1000.capture_ro_ops * 12, "w1 ops: {w1_100:?} {w1_1000:?} {w1_10000:?}");
    assert!(w1_10000.verify_closure_captures <= w1_1000.verify_closure_captures * 12, "w1 verify: {w1_1000:?} {w1_10000:?}");
    assert_eq!(w1_10000.capture_ro_bodies, 1);

    // #2: N captures modified at the end of a large closure body.
    let w2 = |n: usize| {
        let modes = vec![CaptureMode::InPlace; n];
        let tmp = (n + 1) as u32;
        let mut stmts = Vec::with_capacity(2 * n);
        for _ in 0..n {
            stmts.push(StmtKind::Assign(p(tmp), Rvalue::Use(Operand::Const(Const::Int(1)))));
        }
        for i in 0..n {
            stmts.push(StmtKind::Assign(p((i + 1) as u32), Rvalue::Use(Operand::Const(Const::Int(2)))));
        }
        let (clo, _) = mk_closure("clo", n, 0, stmts, modes.clone());
        let caller = mk_caller("clo", n, modes);
        let (sums, w) = measure(&[caller, clo]);
        assert_eq!(sums.capture_read_only("clo", 0), Some(false));
        assert_eq!(sums.capture_read_only("clo", n - 1), Some(false));
        w
    };
    let (w2_100, w2_1000, w2_10000) = (w2(100), w2(1000), w2(10000));
    assert!(w2_10000.capture_ro_stmts <= w2_1000.capture_ro_stmts * 12, "w2 stmts: {w2_100:?} {w2_1000:?} {w2_10000:?}");
    assert!(w2_10000.capture_ro_ops <= w2_1000.capture_ro_ops * 12, "w2 ops: {w2_100:?} {w2_1000:?} {w2_10000:?}");

    // #3: N ordinary parameters and only 2 captures (ordinary parameters are NOT classified).
    let w3 = |n_extra: usize| {
        let modes = vec![CaptureMode::InPlace, CaptureMode::ByValue];
        let (clo, _) = mk_closure("clo", 2, n_extra, vec![StmtKind::Assign(p(1), Rvalue::Use(Operand::Const(Const::Int(1))))], modes.clone());
        let caller = mk_caller("clo", 2, modes);
        let (sums, w) = measure(&[caller, clo]);
        assert_eq!(sums.capture_read_only("clo", 0), Some(false));
        assert_eq!(sums.capture_read_only("clo", 1), Some(true));
        assert_eq!(sums.capture_read_only("clo", 2), None);
        assert_eq!(w.capture_ro_captures, 2);
        w
    };
    let (w3_100, w3_1000, w3_10000) = (w3(100), w3(1000), w3(10000));
    assert_eq!((w3_100.capture_ro_captures, w3_1000.capture_ro_captures, w3_10000.capture_ro_captures), (2, 2, 2));
    // `cap_of` is sized by `body.locals.len()` (L), so index init grows linearly with extra ordinary args.
    assert_eq!((w3_100.capture_ro_index_init, w3_1000.capture_ro_index_init, w3_10000.capture_ro_index_init), (104, 1004, 10004));

    // #4 & #5: nested closures with mixed modes and many inner operands.
    let w5 = |n: usize| {
        let modes = vec![CaptureMode::InPlace; n];
        let inner_modes: Vec<_> = (0..n).map(|i| if i % 2 == 0 { CaptureMode::ByAddress } else { CaptureMode::ByValue }).collect();
        let inner_caps: Vec<_> = (0..n).map(|i| Operand::Copy(p((i + 1) as u32))).collect();
        let tmp = (n + 1) as u32;
        let stmts = vec![StmtKind::Assign(p(tmp), Rvalue::Closure { function: "inner".into(), captures: inner_caps, modes: inner_modes.clone(), owned_refs: vec![false; n], arena: ArenaTarget::Current })];
        let (outer, _) = mk_closure("outer", n, 0, stmts, modes.clone());
        let (inner, _) = mk_closure("inner", n, 0, vec![], inner_modes);
        let caller = mk_caller("outer", n, modes);
        let (sums, w) = measure(&[caller, outer, inner]);
        assert_eq!(sums.capture_read_only("outer", 0), Some(false));
        assert_eq!(sums.capture_read_only("outer", 1), Some(true));
        w
    };
    let (w5_100, w5_1000, w5_10000) = (w5(100), w5(1000), w5(10000));
    assert!(w5_10000.capture_ro_ops <= w5_1000.capture_ro_ops * 12, "w5 ops: {w5_100:?} {w5_1000:?} {w5_10000:?}");
    assert!(w5_10000.summaries_env_modes <= w5_1000.summaries_env_modes * 12, "w5 env_modes: {w5_1000:?} {w5_10000:?}");

    eprintln!(
        "MIR_CAPTURE_WORK\nw1_100={w1_100:?}\nw1_1000={w1_1000:?}\nw1_10000={w1_10000:?}\nw2_1000={w2_1000:?}\nw2_10000={w2_10000:?}\nw3_10000={w3_10000:?}\nw5_1000={w5_1000:?}\nw5_10000={w5_10000:?}"
    );
}

#[test]
fn read_only_captures_non_contiguous_locals_and_exhaustive_ops() {
    use crate::hir::CaptureMode;
    let e = env();
    // Place an unrelated Temp between capture Arg locals to prove we do NOT rely on `Local(i + 1)`.
    let locals = vec![
        local(e.int, LocalKind::Return), // 0
        local(e.int, LocalKind::Temp),   // 1 (unrelated temp)
        local(e.int, LocalKind::Arg),    // 2 -> capture 0
        local(e.int, LocalKind::Temp),   // 3 (unrelated temp)
        local(e.int, LocalKind::Arg),    // 4 -> capture 1
        local(e.int, LocalKind::Arg),    // 5 -> capture 2
    ];
    let stmts = vec![
        stmt(StmtKind::Move { dst: p(1), src: p(2) }),
        stmt(StmtKind::Ref(RefOp::Drop(Operand::Copy(p(4))))),
        stmt(StmtKind::Intrinsic { dst: None, op: IntrinsicOp::PrintInt, args: vec![Operand::Copy(p(5))], arena: None }),
    ];
    let b = Body {
        name: "non_contig".into(),
        locals,
        blocks: vec![Block { stmts, term: term(TermKind::Return) }],
        regions: vec![RegionInfo { parent: None, site: RegionSite::Block, arena: 0 }],
        abi: CallAbi::default(),
        ret: Local(0),
        classes: Default::default(),
        env_modes: vec![CaptureMode::InPlace, CaptureMode::InPlace, CaptureMode::ByValue],
        openings: Vec::new(),
    };
    assert_eq!(crate::mir::lease::read_only_captures(&b, &e.tcx), vec![false, false, true]);

    // Fail-closed: absent capture info must never prove immutability (`capture_fixed` stays `false`).
    assert!(!crate::mir::lease::capture_fixed(CaptureMode::InPlace, false));
    assert!(!crate::mir::lease::capture_fixed(CaptureMode::ByAddress, true));
    let ref_caller = Body {
        name: "missing_callee".into(),
        locals: vec![local(e.int, LocalKind::Return), local(e.handle, LocalKind::Temp), local(e.handle, LocalKind::Val)],
        blocks: vec![Block {
            stmts: vec![stmt(StmtKind::Assign(
                p(1),
                Rvalue::Closure {
                    function: "unknown_clo".into(),
                    captures: vec![Operand::Move(p(2))],
                    modes: vec![CaptureMode::InPlace],
                    owned_refs: vec![true],
                    arena: ArenaTarget::Current,
                },
            ))],
            term: term(TermKind::Return),
        }],
        regions: vec![RegionInfo { parent: None, site: RegionSite::Block, arena: 0 }],
        abi: CallAbi::default(),
        ret: Local(0),
        classes: Default::default(),
        env_modes: Vec::new(),
        openings: Vec::new(),
    };
    let empty_sums = crate::mir::Summaries::of(&[ref_caller.clone()], &e.tcx);
    assert_eq!(empty_sums.capture_read_only("unknown_clo", 0), None);
    let empty_ro = std::collections::BTreeMap::new();
    assert!(crate::mir::lease::may_capture_arena_ref(&ref_caller, &e.tcx, &empty_ro));
    let known_ro = std::collections::BTreeMap::from([("unknown_clo".to_string(), vec![true])]);
    assert!(!crate::mir::lease::may_capture_arena_ref(&ref_caller, &e.tcx, &known_ro));
}

#[test]
fn closure_capture_metadata_requires_one_mode_and_ownership_flag_per_operand() {
    use crate::hir::CaptureMode::ByValue;

    let mut e = env();
    let callable = e.tcx.func(vec![], e.int);
    let mut callee = body(&e, vec![StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(1))))], TermKind::Return);
    callee.name = "read_capture".into();
    callee.locals[1] = local(e.int, LocalKind::Arg);
    callee.env_modes = vec![ByValue];
    for (mode_count, owned_count) in [(1, 1), (0, 1), (2, 1), (1, 0), (1, 2)] {
        let closure = Rvalue::Closure {
            function: callee.name.clone(),
            captures: vec![Operand::Copy(p(3))],
            modes: vec![ByValue; mode_count],
            owned_refs: vec![false; owned_count],
            arena: ArenaTarget::Current,
        };
        let mut caller = body(
            &e,
            vec![StmtKind::RegionEnter(RegionId(0)), set(3, 7), StmtKind::Assign(p(1), closure), set(0, 0), StmtKind::RegionExit(RegionId(0))],
            TermKind::Return,
        );
        caller.locals[1] = local(callable, LocalKind::Temp);
        caller.locals.push(local(e.int, LocalKind::Temp));
        let summaries = super::Summaries::of([&caller, &callee], &e.tcx);
        let errors: Vec<_> = verify_with(&caller, &e.tcx, &summaries).into_iter().map(|error| error.message).collect();

        if (mode_count, owned_count) == (1, 1) {
            assert!(errors.is_empty(), "{errors:?}");
        } else {
            has(&errors, &format!("has 1 captures, {mode_count} modes, and {owned_count} owned_refs"));
        }
    }
}

#[test]
fn closure_capture_read_only_summary_distinguishes_nested_capture_modes() {
    use crate::hir::CaptureMode::{ByAddress, ByValue, InPlace};

    let e = env();
    let mut outer = body(
        &e,
        vec![StmtKind::Assign(
            p(1),
            Rvalue::Closure {
                function: "nested".into(),
                captures: vec![Operand::Copy(p(3)), Operand::Copy(p(4)), Operand::Move(p(5))],
                modes: vec![ByValue, ByAddress, InPlace],
                owned_refs: vec![false; 3],
                arena: ArenaTarget::Current,
            },
        )],
        TermKind::Return,
    );
    outer.locals.extend((0..3).map(|_| local(e.int, LocalKind::Arg)));
    outer.env_modes = vec![ByValue, ByAddress, InPlace];

    assert_eq!(super::lease::read_only_captures(&outer, &e.tcx), vec![true, false, false]);
}


// ============================================================================
// M3 / #555 A: Negative mutated-MIR tests (second line of defense, INV-3.8)
// ============================================================================

#[test]
fn m3_mutated_mir_reuse_consumed_fnonce_and_double_call_move() {
    use crate::ty::ClosureKind;
    let mut e = env();
    let fnonce = e.tcx.func_of(ClosureKind::FnOnce, vec![], e.int);
    // Case 1 & 2: CallClosure(Move(f)) followed by CallClosure(Move(f)) -> check_values rejects!
    let mut b = body(&e, vec![], TermKind::Return);
    b.locals[1] = local(fnonce, LocalKind::Arg);
    b.locals.push(local(e.int, LocalKind::Temp)); // _3
    b.locals.push(local(e.int, LocalKind::Temp)); // _4
    b.blocks = vec![
        Block {
            stmts: vec![],
            term: term(TermKind::CallClosure {
                callee: Operand::Move(p(1)),
                args: vec![],
                hidden: vec![],
                dest: p(3),
                target: Some(BlockId(1)),
            }),
        },
        Block {
            stmts: vec![],
            term: term(TermKind::CallClosure {
                callee: Operand::Move(p(1)),
                args: vec![],
                hidden: vec![],
                dest: p(4),
                target: Some(BlockId(2)),
            }),
        },
        Block { stmts: vec![stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(4)))))], term: term(TermKind::Return) },
    ];
    has(&messages(&e, &b), "read after it was moved");

    // Case 1 (reuse after move in Assign): CallClosure(Move(f)) followed by Assign(_5, Use(Move(f)))
    b.locals.push(local(fnonce, LocalKind::Val)); // _5
    b.blocks[1] = Block {
        stmts: vec![
            stmt(StmtKind::Assign(p(5), Rvalue::Use(Operand::Move(p(1))))),
            stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(3))))),
        ],
        term: term(TermKind::Return),
    };
    b.blocks.truncate(2);
    has(&messages(&e, &b), "read after it was moved");
}

#[test]
fn m3_mutated_mir_fnonce_callee_copy_rejected() {
    use crate::ty::ClosureKind;
    let mut e = env();
    let fnonce = e.tcx.func_of(ClosureKind::FnOnce, vec![], e.int);
    // Case 2b / 4 / 8: Mutating CallClosure callee from Move(f) to Copy(f) must be rejected independently!
    let mut b = body(&e, vec![], TermKind::Return);
    b.locals[1] = local(fnonce, LocalKind::Arg);
    b.locals.push(local(e.int, LocalKind::Temp)); // _3
    b.blocks = vec![
        Block {
            stmts: vec![],
            term: term(TermKind::CallClosure {
                callee: Operand::Copy(p(1)),
                args: vec![],
                hidden: vec![],
                dest: p(3),
                target: Some(BlockId(1)),
            }),
        },
        Block { stmts: vec![stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(3)))))], term: term(TermKind::Return) },
    ];
    has(&messages(&e, &b), "FnOnce");
}

#[test]
fn m3_mutated_mir_fnonce_alias_assign_copy_rejected() {
    use crate::ty::ClosureKind;
    let mut e = env();
    let fnonce = e.tcx.func_of(ClosureKind::FnOnce, vec![], e.int);
    // Case 11: Hiding effect via alias Assign(g, Use(Copy(f))) must be rejected!
    let mut b = body(
        &e,
        vec![
            StmtKind::Assign(p(3), Rvalue::Use(Operand::Copy(p(1)))),
            StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0)))),
        ],
        TermKind::Return,
    );
    b.locals[1] = local(fnonce, LocalKind::Arg);
    b.locals.push(local(fnonce, LocalKind::Val)); // _3
    has(&messages(&e, &b), "FnOnce");
}

#[test]
fn m3_mutated_mir_fnonce_copy_into_and_return_copy_and_temp_copy_rejected() {
    use crate::ty::ClosureKind;
    let mut e = env();
    let fnonce = e.tcx.func_of(ClosureKind::FnOnce, vec![], e.int);
    // CopyInto on bare local FnOnce rejected
    let mut b = body(
        &e,
        vec![
            StmtKind::RegionEnter(RegionId(0)),
            StmtKind::CopyInto { dst: p(3), src: p(1), arena: ArenaTarget::Current },
            StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0)))),
            StmtKind::RegionExit(RegionId(0)),
        ],
        TermKind::Return,
    );
    b.locals[1] = local(fnonce, LocalKind::Arg);
    b.locals.push(local(fnonce, LocalKind::Val)); // _3
    has(&messages(&e, &b), "FnOnce");

    // Return of FnOnce via Assign(_ret, Use(Copy(f))) rejected
    let mut b_ret = body(&e, vec![StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(1))))], TermKind::Return);
    b_ret.locals[0] = local(fnonce, LocalKind::Return);
    b_ret.locals[1] = local(fnonce, LocalKind::Arg);
    has(&messages(&e, &b_ret), "FnOnce");

    // Temp FnOnce passed via Copy rejected
    let mut b_tmp = body(&e, vec![], TermKind::Return);
    b_tmp.locals[1] = local(fnonce, LocalKind::Arg);
    b_tmp.locals.push(local(fnonce, LocalKind::Temp)); // _3
    b_tmp.locals.push(local(e.int, LocalKind::Temp)); // _4
    b_tmp.blocks = vec![
        Block {
            stmts: vec![stmt(StmtKind::Assign(p(3), Rvalue::Use(Operand::Move(p(1)))))],
            term: term(TermKind::CallClosure {
                callee: Operand::Copy(p(3)),
                args: vec![],
                hidden: vec![],
                dest: p(4),
                target: Some(BlockId(1)),
            }),
        },
        Block { stmts: vec![stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(4)))))], term: term(TermKind::Return) },
    ];
    has(&messages(&e, &b_tmp), "FnOnce");
}

#[test]
fn m3_mutated_mir_fnonce_call_arg_copy_and_closure_capture_copy_rejected() {
    use crate::hir::CaptureMode::{ByValue, InPlace};
    use crate::ty::ClosureKind;
    let mut e = env();
    let fnonce = e.tcx.func_of(ClosureKind::FnOnce, vec![], e.int);
    let callable = e.tcx.func_of(ClosureKind::Fn, vec![fnonce], e.int);
    // Case 5b: CallClosure passing FnOnce arg via Copy instead of Move
    let mut b = body(&e, vec![], TermKind::Return);
    b.locals[1] = local(callable, LocalKind::Arg);
    b.locals.push(local(fnonce, LocalKind::Arg)); // _3
    b.locals.push(local(e.int, LocalKind::Temp)); // _4
    b.blocks = vec![
        Block {
            stmts: vec![],
            term: term(TermKind::CallClosure {
                callee: Operand::Copy(p(1)),
                args: vec![Operand::Copy(p(3))],
                hidden: vec![],
                dest: p(4),
                target: Some(BlockId(1)),
            }),
        },
        Block { stmts: vec![stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(4)))))], term: term(TermKind::Return) },
    ];
    has(&messages(&e, &b), "FnOnce");

    // Rvalue::Closure capturing FnOnce with Copy instead of Move
    let mut b_clo = body(
        &e,
        vec![
            StmtKind::RegionEnter(RegionId(0)),
            StmtKind::Assign(
                p(4),
                Rvalue::Closure {
                    function: "c".into(),
                    captures: vec![Operand::Copy(p(3))],
                    modes: vec![InPlace],
                    owned_refs: vec![false],
                    arena: ArenaTarget::Current,
                },
            ),
            StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0)))),
            StmtKind::RegionExit(RegionId(0)),
        ],
        TermKind::Return,
    );
    b_clo.locals[1] = local(e.int, LocalKind::Temp);
    b_clo.locals.push(local(fnonce, LocalKind::Arg)); // _3
    b_clo.locals.push(local(fnonce, LocalKind::Temp)); // _4
    has(&messages(&e, &b_clo), "FnOnce");

    // Rvalue::Closure capturing FnOnce with Move but mode == ByValue (must be InPlace!)
    b_clo.blocks[0].stmts[1].kind = StmtKind::Assign(
        p(4),
        Rvalue::Closure {
            function: "c".into(),
            captures: vec![Operand::Move(p(3))],
            modes: vec![ByValue],
            owned_refs: vec![false],
            arena: ArenaTarget::Current,
        },
    );
    has(&messages(&e, &b_clo), "FnOnce");
}

#[test]
fn m3_mutated_mir_call_closure_bad_callee_bad_sig_missing_ref_clone_double_drop_unsettled_lease() {
    let mut e = env();
    let fn_ref = e.tcx.func(vec![e.handle], e.int);
    // Case 4 (non-callable callee)
    let mut b_bad_callee = body(&e, vec![], TermKind::Return);
    b_bad_callee.locals[1] = local(e.int, LocalKind::Arg);
    b_bad_callee.locals.push(local(e.int, LocalKind::Temp)); // _3
    b_bad_callee.blocks = vec![
        Block {
            stmts: vec![],
            term: term(TermKind::CallClosure {
                callee: Operand::Copy(p(1)),
                args: vec![],
                hidden: vec![],
                dest: p(3),
                target: Some(BlockId(1)),
            }),
        },
        Block { stmts: vec![stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(3)))))], term: term(TermKind::Return) },
    ];
    has(&messages(&e, &b_bad_callee), "closure callee");

    // Case 7 (signature arity mismatch on CallClosure)
    let mut b_bad_sig = b_bad_callee.clone();
    b_bad_sig.locals[1] = local(fn_ref, LocalKind::Arg);
    has(&messages(&e, &b_bad_sig), "wrong number of arguments");

    // Case 5a & 6 (missing RefClone: passing Ref variable directly instead of moved Ref temp to CallClosure)
    let mut b_no_clone = body(&e, vec![], TermKind::Return);
    b_no_clone.locals[1] = local(fn_ref, LocalKind::Arg);
    b_no_clone.locals.push(local(e.handle, LocalKind::Var)); // _3 (Var, not Temp!)
    b_no_clone.locals.push(local(e.int, LocalKind::Temp)); // _4
    b_no_clone.blocks = vec![
        Block {
            stmts: vec![
                stmt(StmtKind::RegionEnter(RegionId(0))),
                stmt(ref_create(3)),
            ],
            term: term(TermKind::CallClosure {
                callee: Operand::Copy(p(1)),
                args: vec![Operand::Copy(p(3))],
                hidden: vec![],
                dest: p(4),
                target: Some(BlockId(1)),
            }),
        },
        Block {
            stmts: vec![
                stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(4))))),
                stmt(StmtKind::RegionExit(RegionId(0))),
            ],
            term: term(TermKind::Return),
        },
    ];
    has(&messages(&e, &b_no_clone), "Ref temporary");

    // Case 9 (double drop / double consumption of Ref temp passed to CallClosure + RefOp::Drop)
    let mut b_dbl = body(&e, vec![], TermKind::Return);
    b_dbl.locals.push(local(fn_ref, LocalKind::Arg)); // _3
    b_dbl.locals.push(local(e.int, LocalKind::Temp)); // _4
    b_dbl.blocks = vec![
        Block {
            stmts: vec![
                stmt(StmtKind::RegionEnter(RegionId(0))),
                stmt(ref_create(1)),
            ],
            term: term(TermKind::CallClosure {
                callee: Operand::Copy(p(3)),
                args: vec![Operand::Move(p(1))],
                hidden: vec![],
                dest: p(4),
                target: Some(BlockId(1)),
            }),
        },
        Block {
            stmts: vec![
                stmt(StmtKind::Ref(RefOp::Drop(Operand::Move(p(1))))),
                stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(4))))),
                stmt(StmtKind::RegionExit(RegionId(0))),
            ],
            term: term(TermKind::Return),
        },
    ];
    has(&messages(&e, &b_dbl), "live");

    // Case 10 (unsettled Ref temporary left live at Return)
    let b_leak = body(
        &e,
        vec![
            StmtKind::RegionEnter(RegionId(0)),
            ref_create(1),
            StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0)))),
            StmtKind::RegionExit(RegionId(0)),
        ],
        TermKind::Return,
    );
    has(&messages(&e, &b_leak), "Ref temporaries");
}

#[test]
fn m3_mutated_mir_fnonce_coerced_to_fn_rejected_by_flows() {
    use crate::ty::ClosureKind;
    let mut e = env();
    let fnonce = e.tcx.func_of(ClosureKind::FnOnce, vec![], e.int);
    let fn_ty = e.tcx.func_of(ClosureKind::Fn, vec![], e.int);
    // Assigning FnOnce to Fn slot must be rejected by check_flows!
    let mut b = body(
        &e,
        vec![
            StmtKind::Assign(p(3), Rvalue::Use(Operand::Move(p(1)))),
            StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0)))),
        ],
        TermKind::Return,
    );
    b.locals[1] = local(fnonce, LocalKind::Arg);
    b.locals.push(local(fn_ty, LocalKind::Val)); // _3
    has(&messages(&e, &b), "flows into");
}

#[test]
fn cr_mir_verify_rejects_fnonce_reborrow_at_all_consuming_sites() {
    use crate::hir::CaptureMode;
    use crate::ty::ClosureKind;
    let mut tcx = crate::frontend::check("fun main() {\n var v = Vec::<i32>()\n v.push(1)\n}\n").tcx;
    let (int, unit, boolean) = (tcx.prim_id(Prim::I32), tcx.prim_id(Prim::Unit), tcx.prim_id(Prim::Bool));
    let handle = tcx.arena_ref(int);
    let mut e = Env { tcx, int, unit, handle, boolean };
    let fnonce = e.tcx.func_of(ClosureKind::FnOnce, vec![], e.int);
    let fn_with_arg = e.tcx.func_of(ClosureKind::Fn, vec![fnonce], e.int);

    // 1. Assign
    let mut b = body(&e, vec![StmtKind::Assign(p(3), Rvalue::Use(Operand::Reborrow(p(1)))), StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0))))], TermKind::Return);
    b.locals[1] = local(fnonce, LocalKind::Arg);
    b.locals.push(local(fnonce, LocalKind::Val));
    has(&messages(&e, &b), "FnOnce");

    // 2. Call argument
    let mut b = body(&e, vec![], TermKind::Return);
    b.locals[1] = local(fnonce, LocalKind::Arg);
    b.locals.push(local(e.int, LocalKind::Temp));
    b.blocks = vec![
        Block { stmts: vec![], term: term(TermKind::Call { callee: "sink".into(), args: vec![Operand::Reborrow(p(1))], hidden: vec![], dest: p(3), target: Some(BlockId(1)), ret_borrows: vec![], ret_origin: Default::default(), vec_method: None }) },
        Block { stmts: vec![stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(3)))))], term: term(TermKind::Return) },
    ];
    has(&messages(&e, &b), "FnOnce");

    // 3. CallClosure.callee
    let mut b = body(&e, vec![], TermKind::Return);
    b.locals[1] = local(fnonce, LocalKind::Arg);
    b.locals.push(local(e.int, LocalKind::Temp));
    b.blocks = vec![
        Block { stmts: vec![], term: term(TermKind::CallClosure { callee: Operand::Reborrow(p(1)), args: vec![], hidden: vec![], dest: p(3), target: Some(BlockId(1)) }) },
        Block { stmts: vec![stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(3)))))], term: term(TermKind::Return) },
    ];
    has(&messages(&e, &b), "FnOnce");

    // 4. CallClosure.args
    let mut b = body(&e, vec![], TermKind::Return);
    b.locals[1] = local(fn_with_arg, LocalKind::Arg);
    b.locals.push(local(fnonce, LocalKind::Arg)); // _3
    b.locals.push(local(e.int, LocalKind::Temp)); // _4
    b.blocks = vec![
        Block { stmts: vec![], term: term(TermKind::CallClosure { callee: Operand::Copy(p(1)), args: vec![Operand::Reborrow(p(3))], hidden: vec![], dest: p(4), target: Some(BlockId(1)) }) },
        Block { stmts: vec![stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(4)))))], term: term(TermKind::Return) },
    ];
    has(&messages(&e, &b), "FnOnce");

    // 5. SlotStore
    let buf_ty = e.tcx.buf_of(fnonce);
    let mut b = body(
        &e,
        vec![
            StmtKind::RegionEnter(RegionId(0)),
            StmtKind::Intrinsic { dst: None, op: IntrinsicOp::SlotStore, args: vec![Operand::Copy(p(3)), Operand::Const(Const::Int(0)), Operand::Reborrow(p(1))], arena: Some(ArenaTarget::Current) },
            StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0)))),
            StmtKind::RegionExit(RegionId(0)),
        ],
        TermKind::Return,
    );
    b.locals[1] = local(fnonce, LocalKind::Arg);
    let buf_idx = b.locals.len() as u32;
    b.locals.push(local(buf_ty, LocalKind::Arg));
    if let StmtKind::Intrinsic { args, .. } = &mut b.blocks[0].stmts[1].kind {
        args[0] = Operand::Copy(p(buf_idx));
    }
    has(&messages(&e, &b), "FnOnce");

    // 6. Rvalue::Closure capture
    let mut b = body(
        &e,
        vec![
            StmtKind::RegionEnter(RegionId(0)),
            StmtKind::Assign(p(3), Rvalue::Closure { function: "c".into(), captures: vec![Operand::Reborrow(p(1))], modes: vec![CaptureMode::InPlace], owned_refs: vec![false], arena: ArenaTarget::Current }),
            StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0)))),
            StmtKind::RegionExit(RegionId(0)),
        ],
        TermKind::Return,
    );
    b.locals[1] = local(fnonce, LocalKind::Arg);
    let dst_idx = b.locals.len() as u32;
    b.locals.push(local(fnonce, LocalKind::Temp));
    if let StmtKind::Assign(dst, _) = &mut b.blocks[0].stmts[1].kind {
        *dst = p(dst_idx);
    }
    has(&messages(&e, &b), "FnOnce");
}

#[test]
fn cr_mir_verify_rejects_duplicate_move_in_single_operation() {
    use crate::hir::CaptureMode;
    use crate::ty::ClosureKind;
    let mut e = env();
    let fnonce = e.tcx.func_of(ClosureKind::FnOnce, vec![], e.int);
    let fn_two = e.tcx.func_of(ClosureKind::Fn, vec![fnonce, fnonce], e.int);
    let fnonce_one = e.tcx.func_of(ClosureKind::FnOnce, vec![fnonce], e.int);

    // 1. CallClosure repeated arg: [move _3, move _3]
    let mut b = body(&e, vec![], TermKind::Return);
    b.locals[1] = local(fn_two, LocalKind::Arg);
    b.locals.push(local(fnonce, LocalKind::Arg)); // _3
    b.locals.push(local(e.int, LocalKind::Temp)); // _4
    b.blocks = vec![
        Block { stmts: vec![], term: term(TermKind::CallClosure { callee: Operand::Copy(p(1)), args: vec![Operand::Move(p(3)), Operand::Move(p(3))], hidden: vec![], dest: p(4), target: Some(BlockId(1)) }) },
        Block { stmts: vec![stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(4)))))], term: term(TermKind::Return) },
    ];
    has(&messages(&e, &b), "more than once");

    // 2. CallClosure callee also used as arg: callee=move _1, args=[move _1]
    let mut b = body(&e, vec![], TermKind::Return);
    b.locals[1] = local(fnonce_one, LocalKind::Arg);
    b.locals.push(local(e.int, LocalKind::Temp)); // _3
    b.blocks = vec![
        Block { stmts: vec![], term: term(TermKind::CallClosure { callee: Operand::Move(p(1)), args: vec![Operand::Move(p(1))], hidden: vec![], dest: p(3), target: Some(BlockId(1)) }) },
        Block { stmts: vec![stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(3)))))], term: term(TermKind::Return) },
    ];
    has(&messages(&e, &b), "more than once");

    // 3. Call repeated arg: [move _1, move _1]
    let mut b = body(&e, vec![], TermKind::Return);
    b.locals[1] = local(fnonce, LocalKind::Arg);
    b.locals.push(local(e.int, LocalKind::Temp)); // _3
    b.blocks = vec![
        Block { stmts: vec![], term: term(TermKind::Call { callee: "dup".into(), args: vec![Operand::Move(p(1)), Operand::Move(p(1))], hidden: vec![], dest: p(3), target: Some(BlockId(1)), ret_borrows: vec![], ret_origin: Default::default(), vec_method: None }) },
        Block { stmts: vec![stmt(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(p(3)))))], term: term(TermKind::Return) },
    ];
    has(&messages(&e, &b), "more than once");

    // 4. Rvalue::Closure repeated capture: [move _1, move _1]
    let mut b = body(
        &e,
        vec![
            StmtKind::RegionEnter(RegionId(0)),
            StmtKind::Assign(p(3), Rvalue::Closure { function: "c".into(), captures: vec![Operand::Move(p(1)), Operand::Move(p(1))], modes: vec![CaptureMode::InPlace, CaptureMode::InPlace], owned_refs: vec![false, false], arena: ArenaTarget::Current }),
            StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0)))),
            StmtKind::RegionExit(RegionId(0)),
        ],
        TermKind::Return,
    );
    b.locals[1] = local(fnonce, LocalKind::Arg);
    b.locals.push(local(fnonce, LocalKind::Temp));
    has(&messages(&e, &b), "more than once");

    // 5. Valid self-reassign `_1 = move _1` remains valid (source checked before dest defined).
    let mut b = body(
        &e,
        vec![
            StmtKind::Assign(p(1), Rvalue::Use(Operand::Move(p(1)))),
            StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0)))),
        ],
        TermKind::Return,
    );
    b.locals[1] = local(fnonce, LocalKind::Arg);
    assert!(messages(&e, &b).is_empty(), "valid self-move failed: {:?}", messages(&e, &b));
}
