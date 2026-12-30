//! The dictionary against the old walk, the old `looks_at_target`, a golden per variant, and the access oracle (`access`).
use std::collections::{BTreeMap, BTreeSet};

use super::super::body::*;
use super::access::{self, name as path, value as operand, Access, World};
use super::old;
use super::*;
use crate::hir::CaptureMode;
use crate::ty::{TyCtx, TyId};

fn l(n: u32) -> Local {
    Local(n)
}

fn place(local: u32, proj: Vec<Proj>) -> Place {
    Place { local: l(local), proj }
}

fn index(n: u32) -> Proj {
    Proj::Index(Box::new(Operand::Copy(Place::local(l(n)))))
}

/// Every shape a place takes, projections after projections too.
fn shapes() -> Vec<Vec<Proj>> {
    vec![vec![], vec![Proj::Deref], vec![Proj::Field(1)], vec![Proj::Deref, Proj::Field(1)], vec![Proj::Variant(1), Proj::Field(0)], vec![Proj::Some], vec![index(9)], vec![index(9), Proj::Field(2), index(9)]]
}

fn forms(p: &Place) -> [Operand; 4] {
    [Operand::Copy(p.clone()), Operand::Move(p.clone()), Operand::Reborrow(p.clone()), Operand::Const(Const::None)]
}

const ARENAS: [ArenaTarget; 8] =
    [ArenaTarget::Current, ArenaTarget::Region(RegionId(1)), ArenaTarget::Home(Local(3)), ArenaTarget::ObjectArena(Local(4)), ArenaTarget::Fresh(5), ArenaTarget::ResultSink, ArenaTarget::CallerParent, ArenaTarget::Root];

const INTRINSICS: [IntrinsicOp; 22] = {
    use IntrinsicOp::*;
    [PrintInt, PrintlnInt, PrintStr, PrintlnStr, StringEq, Utf8Valid, StringFromUtf8, Concat, StrongCount, WeakCount, BufAlloc, BufEmpty, SlotLoad, SlotStore, SlotTake, SlotDrop, SlotView, SlotViewRw, BufGrow, SegGrow, BufCap, ArenaOf]
};

/// Every statement variant and flag, over the source `s`, its form `o`, a second operand `o2`, the destination `d` and the arena `a`.
pub(in crate::mir) fn stmts(s: &Place, o: &Operand, o2: &Operand, d: &Place, a: &ArenaTarget, ty: TyId) -> Vec<StmtKind> {
    let (d, a) = (|| d.clone(), || a.clone());
    let mut v = vec![
        StmtKind::Assign(d(), Rvalue::Use(o.clone())),
        StmtKind::Assign(d(), Rvalue::Unary(MirUnOp::Not, o.clone())),
        StmtKind::Assign(d(), Rvalue::Cast(o.clone(), ty)),
        StmtKind::Assign(d(), Rvalue::Binary(crate::ast::BinOp::Add, o.clone(), o2.clone())),
        StmtKind::Assign(d(), Rvalue::Len(s.clone())),
        StmtKind::Assign(d(), Rvalue::Slice { base: o.clone(), lo: o2.clone(), hi: o.clone() }),
        StmtKind::Alloc { dst: d(), kind: AllocKind::Object { class: "N".into() }, arena: a() },
        StmtKind::ArenaCreateDynamic { dst: l(7), parent: a(), scoped: true },
        StmtKind::RegisterStrongRoot { owner: a(), arena: l(7) },
        StmtKind::CopyInto { dst: d(), src: s.clone(), arena: a() },
        StmtKind::Promote { dst: d(), src: s.clone(), arena: a() },
        StmtKind::Borrow { dst: d(), src: s.clone(), rw: false },
        StmtKind::Borrow { dst: d(), src: s.clone(), rw: true },
        StmtKind::Move { dst: d(), src: s.clone() },
        StmtKind::Ref(RefOp::Create { dst: d(), source: a(), target: ArenaTarget::Root, object: o.clone(), adaptive: true }),
        StmtKind::Ref(RefOp::Clone { dst: d(), src: o.clone() }),
        StmtKind::Ref(RefOp::MoveOut { dst: d(), src: s.clone() }),
        StmtKind::Ref(RefOp::Drop(o.clone())),
        StmtKind::Ref(RefOp::Eq { dst: d(), lhs: o.clone(), rhs: o2.clone() }),
        StmtKind::Ref(RefOp::Count { dst: d(), value: o.clone(), weak: true }),
        StmtKind::Ref(RefOp::IsNone { dst: d(), value: o.clone() }),
        StmtKind::Observe { obs: l(5), object: l(6), absent: l(7), value: o.clone() },
        StmtKind::ObservationRegister { arena: a(), obs: l(5) },
        StmtKind::ObservationRelease(l(5)),
        StmtKind::RegisterDrop { arena: a(), place: s.clone(), glue: DropGlue::RefSlot },
        StmtKind::RegisterDrop { arena: a(), place: s.clone(), glue: DropGlue::Enum("E".into()) },
        StmtKind::RegionEnter(RegionId(1)),
        StmtKind::RegionExit(RegionId(1)),
        StmtKind::RegionReset { region: RegionId(1), dst: l(8) },
        StmtKind::StorageLive(l(8)),
        StmtKind::StorageDead(l(8)),
        StmtKind::CollectionSafepoint,
    ];
    for flag in [true, false] {
        v.push(StmtKind::Ref(RefOp::Store { slot: d(), owner: a(), value: o.clone(), fresh: flag, adaptive: true }));
        v.push(StmtKind::Ref(RefOp::Rehome { dst: d(), owner: a(), value: o.clone(), adaptive: false, keep: flag }));
    }
    for m in [CaptureMode::ByValue, CaptureMode::ByAddress, CaptureMode::InPlace] {
        v.push(StmtKind::Assign(d(), Rvalue::Closure { function: "g".into(), captures: vec![o.clone(), o2.clone()], modes: vec![m, CaptureMode::InPlace], owned_refs: vec![false, true], arena: a() }));
    }
    // Two owned references: the second is linked after the first operand was released.
    v.push(StmtKind::Assign(d(), Rvalue::Closure { function: "g".into(), captures: vec![o.clone(), o2.clone()], modes: vec![CaptureMode::InPlace; 2], owned_refs: vec![true; 2], arena: a() }));
    v.push(StmtKind::Assign(d(), Rvalue::Closure { function: "g".into(), captures: vec![], modes: vec![], owned_refs: vec![], arena: a() }));
    for op in INTRINSICS {
        for dst in [Some(d()), None] {
            v.push(StmtKind::Intrinsic { dst, op, args: vec![o.clone(), o2.clone(), o.clone()], arena: Some(a()) });
        }
    }
    v
}

/// Shapes the builder never writes: too few arguments of an intrinsic.
pub(in crate::mir) fn short_stmts(o: &Operand, d: &Place) -> Vec<StmtKind> {
    INTRINSICS.iter().flat_map(|&op| (0..3).flat_map(move |n| [Some(d.clone()), None].map(|dst| StmtKind::Intrinsic { dst, op, args: vec![o.clone(); n], arena: None }))).collect()
}

/// Every terminator variant.
pub(in crate::mir) fn terms(s: &Place, o: &Operand, o2: &Operand, d: &Place, a: &ArenaTarget) -> Vec<TermKind> {
    let bindings = |n: u32| MirArm { pat: MirPat::Bind, bindings: (0..n).map(|j| (l(20 + j), if j == 0 { s.clone() } else { d.clone() })).collect(), target: BlockId(1) };
    let mut v = vec![
        TermKind::Match { scrutinee: s.clone(), arms: vec![bindings(2), bindings(0), bindings(1)] },
        TermKind::Switch { value: o.clone(), cases: vec![(0, BlockId(1))], otherwise: BlockId(1) },
        TermKind::Goto(BlockId(1)),
        TermKind::Return,
        TermKind::Unreachable,
        TermKind::Abort(AbortReason::Binop),
    ];
    for target in [Some(BlockId(1)), None] {
        v.push(TermKind::Call { callee: "g".into(), args: vec![o.clone(), o2.clone()], hidden: vec![a.clone(), ArenaTarget::Current], dest: d.clone(), target, ret_borrows: vec![0], vec_method: None, ret_origin: Default::default() });
        v.push(TermKind::CallClosure { callee: o.clone(), args: vec![o2.clone()], hidden: vec![a.clone()], dest: d.clone(), target });
    }
    v
}

/// Every place shape for source and destination, every operand form and arena.
pub(in crate::mir) fn each_instance(mut f: impl FnMut(&Place, &Operand, &Operand, &Place, &ArenaTarget)) {
    let mut n = 0;
    for (sx, dx) in shapes().iter().flat_map(|s| shapes().into_iter().map(move |d| (s.clone(), d))) {
        let (s, d) = (place(1, sx), place(2, dx));
        for (k, o) in forms(&s).into_iter().enumerate() {
            let a = ARENAS[(n + k) % ARENAS.len()].clone();
            n += 1;
            f(&s, &o, &forms(&d)[(k + 1) % 4], &d, &a);
        }
    }
}

pub(in crate::mir) fn some_ty() -> TyId {
    crate::frontend::check("fun main() {}").tcx.prim_id(crate::hir::Prim::I32)
}

fn product_stmts(mut f: impl FnMut(&StmtKind)) {
    let ty = some_ty();
    each_instance(|s, o, o2, d, a| stmts(s, o, o2, d, a, ty).iter().chain(&short_stmts(o, d)).for_each(&mut f));
}

fn product_terms(mut f: impl FnMut(&TermKind)) {
    each_instance(|s, o, o2, d, a| terms(s, o, o2, d, a).iter().for_each(&mut f));
}

/// Every body of the programs and fixtures, executable and neutral.
fn corpus(mut f: impl FnMut(&Body)) {
    fn files(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
            if e.is_dir() {
                files(&e, out)
            } else if e.extension().is_some_and(|x| x == "bork") {
                out.push(e)
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut all = vec![];
    for d in ["programs/build", "programs/check"] {
        files(&root.join(d), &mut all)
    }
    all.sort();
    let mut bodies = 0;
    for p in &all {
        let mut c = crate::frontend::check(&std::fs::read_to_string(p).unwrap());
        if !c.is_ok() {
            continue;
        }
        let (Some(h), Some(r)) = (c.hir.take(), c.report.take()) else { continue };
        let Ok(m) = crate::mono::monomorphize(&h, &mut c.tcx, &r) else { continue };
        for b in [crate::mir::build::build_program(&m, &c.tcx).ok(), crate::mir::build::build_program_neutral(&m, &c.tcx).ok()].into_iter().flatten().flatten() {
            bodies += 1;
            f(&b);
        }
    }
    assert!(bodies > 1000, "the corpus is not being read: {bodies} bodies");
}

/// What a `Use` names, by address: the same operand, not an equal one.
fn key(u: Use<'_>) -> (u8, usize) {
    match u {
        Use::Def(p) => (0, p as *const _ as usize),
        Use::Read(p) => (1, p as *const _ as usize),
        Use::Consume(p) => (2, p as *const _ as usize),
        Use::Op(o) => (3, o as *const _ as usize),
        Use::Arena(a) => (4, a as *const _ as usize),
        Use::Local(l) => (5, l.0 as usize),
        Use::Region(r) => (6, r.0 as usize),
    }
}

fn same_uses_stmt(s: &StmtKind) {
    let (mut old, mut new) = (vec![], vec![]);
    s.old_walk(&mut |u| old.push(key(u)));
    s.walk(&mut |u| new.push(key(u)));
    assert_eq!(old, new, "{s:?}");
}

fn same_uses_term(t: &TermKind) {
    let (mut old, mut new) = (vec![], vec![]);
    t.old_walk(&mut |u| old.push(key(u)));
    t.walk(&mut |u| new.push(key(u)));
    assert_eq!(old, new, "{t:?}");
}

#[test]
fn use_is_the_old_walk_on_every_variant_and_shape() {
    product_stmts(same_uses_stmt);
    product_terms(same_uses_term);
}

#[test]
fn use_is_the_old_walk_on_the_corpus() {
    corpus(|b| {
        for k in &b.blocks {
            k.stmts.iter().for_each(|s| same_uses_stmt(&s.kind));
            k.term.iter().for_each(|t| same_uses_term(&t.kind));
        }
    });
}

/// Every statement has an event, and every access of an operand or place goes as far as `looks_at_target` said.
fn depth_as_before(s: &StmtKind) {
    let looks = old::looks_at_target(s);
    let mut events = 0;
    s.events(&mut |e| {
        events += 1;
        if let Event::Read { from: Src::Op(_) | Src::Place(_), depth } | Event::Consume { from: Src::Op(_) | Src::Place(_), depth } = e {
            assert_eq!(depth == Depth::Target, looks, "{s:?}");
        }
    });
    assert!(events > 0, "{s:?}");
}

#[test]
fn depth_is_what_looks_at_target_said() {
    let ty = some_ty();
    each_instance(|s, o, o2, d, a| stmts(s, o, o2, d, a, ty).iter().for_each(depth_as_before));
    corpus(|b| b.blocks.iter().flat_map(|k| &k.stmts).for_each(|s| depth_as_before(&s.kind)));
}

#[test]
fn every_binding_and_result_is_on_one_edge() {
    product_terms(|t| {
        assert_eq!(t.edge_count(), t.successors().len(), "{t:?}");
        let mut events = 0;
        t.events(&mut |_| events += 1);
        assert!(events > 0, "{t:?}");
        let mut written = vec![];
        for i in 0..t.edge_count() {
            t.edge_events(i, &mut |e| {
                if matches!(e, Event::Write { .. }) {
                    written.push(i);
                }
            });
        }
        t.edge_events(t.edge_count(), &mut |e| panic!("{e:?} on an edge that is not there"));
        let want: Vec<usize> = match t {
            TermKind::Match { arms, .. } => arms.iter().enumerate().flat_map(|(i, a)| a.bindings.iter().map(move |_| i)).collect(),
            TermKind::Call { target, .. } | TermKind::CallClosure { target, .. } => target.iter().map(|_| 0).collect(),
            _ => vec![],
        };
        assert_eq!(written, want, "{t:?}");
    });
}

fn render(t: &dyn std::fmt::Debug) -> String {
    // Places as `_1.f0`, so that a change of a sequence reads as one line.
    format!("{t:?}")
        .replace("Place { local: Local(", "_(")
        .replace("), proj: [] }", ")")
        .replace("Local(", "l(")
}

/// One line per event, for one instance of each variant.
fn golden_text() -> String {
    let ty = some_ty();
    let (s, d) = (place(1, vec![Proj::Field(0)]), place(2, vec![]));
    let (o, o2) = (Operand::Copy(s.clone()), Operand::Move(Place::local(l(3))));
    let mut out = String::new();
    for k in stmts(&s, &o, &o2, &d, &ArenaTarget::Current, ty) {
        out += &format!("== {}\n", render(&k));
        k.events(&mut |e| out += &format!("  {}\n", render(&e)));
        k.walk(&mut |u| out += &format!("  use {}\n", render(&u)));
    }
    for t in terms(&s, &o, &o2, &d, &ArenaTarget::Current) {
        out += &format!("== {}\n", render(&t));
        t.events(&mut |e| out += &format!("  {}\n", render(&e)));
        for i in 0..t.edge_count() {
            t.edge_events(i, &mut |e| out += &format!("  edge {i}: {}\n", render(&e)));
        }
        t.walk(&mut |u| out += &format!("  use {}\n", render(&u)));
    }
    out
}

#[test]
fn the_sequence_of_every_variant_is_the_golden_one() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/mir_events.txt");
    let actual = golden_text();
    if std::env::var_os("BORK_BLESS").is_some() {
        std::fs::write(&path, &actual).unwrap();
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_default();
    let first = actual.lines().zip(expected.lines()).position(|(a, b)| a != b);
    assert!(actual == expected, "events changed at line {first:?}; if intended, rerun with BORK_BLESS=1");
}

// --- the access oracle ---

/// The rule of the dictionary: an event on a place includes the reads of its base handles and index operands, however often the place is named.
fn bases(p: &Place, out: &mut Vec<Access>) {
    for (i, x) in p.proj.iter().enumerate() {
        let prefix = Place { local: p.local, proj: p.proj[..i].to_vec() };
        match x {
            Proj::Field(_) | Proj::Some => out.push(Access::Base(path(&prefix))),
            Proj::Index(o) => {
                out.push(Access::Base(path(&prefix)));
                if let Some(q) = o.place() {
                    bases(q, out);
                    out.push(Access::Base(path(q)));
                }
            }
            Proj::Deref | Proj::Variant(_) => {}
        }
    }
}

fn slot_path(s: Slot<'_>) -> String {
    match s {
        Slot::Place(p) => path(p),
        Slot::Local(l) => format!("_{}", l.0),
        Slot::Cell(c) => cell(c),
        Slot::Env(i) => format!("env{i}"),
        Slot::Contents(p) => format!("{}<contents>", path(p)),
    }
}

fn cell(c: Cell<'_>) -> String {
    let at = match c.at {
        At::Index(i) | At::Lend(i) => operand(i),
        At::All => "all".into(),
        At::Next => "next".into(),
    };
    format!("{}<{at}>", operand(c.buf))
}

fn of(o: Of<'_>) -> String {
    match o {
        Of::Emptied(s) => format!("emptied {}", slot_path(s)),
        Of::Previous(s) => format!("previous {}", slot_path(s)),
        Of::Value(v) => format!("value {}", operand(v)),
    }
}

/// What a condition asks about, and the answer of the world.
fn condition(w: &World, c: When<'_>) -> (Option<Access>, bool) {
    let asked = |question, subject| Some(Access::Asked(question, subject));
    match c {
        When::Always => (None, true),
        When::RefElement(buf) => (asked("ref element", source(buf)), w.ref_element),
        When::ClonesRefs(p) => (asked("clones refs", path(p)), w.clones_refs),
        When::KeepsObjects(p) => (asked("keeps objects", path(p)), w.keeps_objects),
        When::Strong(v) => (asked("strong", operand(v)), w.strong),
        When::NotStrong(v) => (asked("strong", operand(v)), !w.strong),
    }
}

/// The value a transfer takes, as the log names it.
fn source(from: Src<'_>) -> String {
    match from {
        Src::Op(o) => operand(o),
        Src::Place(p) => path(p),
        Src::Cell(c) => cell(c),
        Src::Ret => "ret".into(),
    }
}

/// The concrete log an analysis that believes the events would expect, by the documented rules.
fn expected(events: &[Event<'_>], w: &World) -> Vec<Access> {
    let mut log = vec![];
    // The fields of an environment that own nothing have no write of their own: the closure's write names every capture.
    let captures = events.iter().find_map(|e| match e {
        Event::Write { kind: WriteKind::Env { captures, .. }, .. } => Some(*captures),
        _ => None,
    });
    let apart: BTreeSet<u32> = events
        .iter()
        .filter_map(|e| match e {
            Event::Write { to: Slot::Env(i), .. } => Some(*i),
            Event::Expose { index, .. } => Some(*index),
            _ => None,
        })
        .collect();
    let mut stored = 0;
    let mut plain_fields = |upto: u32, log: &mut Vec<Access>| {
        for i in stored..upto {
            if let Some(c) = captures.and_then(|c| c.get(i as usize)).filter(|_| !apart.contains(&i)) {
                log.push(Access::Store(format!("env{i}"), Some(operand(c))));
            }
        }
        stored = stored.max(upto);
    };
    for &e in events {
        match e {
            Event::Read { from, .. } | Event::Consume { from, .. } => match from {
                Src::Op(o) => {
                    if let Some(p) = o.place() {
                        bases(p, &mut log);
                        log.push(Access::Load(path(p)));
                    }
                }
                Src::Place(p) => {
                    bases(p, &mut log);
                    log.push(Access::Load(path(p)));
                }
                Src::Cell(c) => log.push(Access::Load(cell(c))),
                Src::Ret => log.push(Access::Load("ret".into())),
            },
            Event::Write { to, from, kind } => {
                match (to, kind) {
                    (Slot::Env(i), WriteKind::Zero) => plain_fields(i, &mut log),
                    (_, WriteKind::Env { captures, .. }) => plain_fields(captures.len() as u32, &mut log),
                    _ => {}
                }
                if let Slot::Place(p) = to {
                    bases(p, &mut log);
                }
                log.push(if matches!(kind, WriteKind::Zero) { Access::Zero(slot_path(to)) } else { Access::Store(slot_path(to), from.map(source)) });
            }
            Event::Expose { capture, index, .. } => {
                if let Some(p) = capture.place() {
                    bases(p, &mut log);
                    log.push(Access::Address(path(p), index));
                }
            }
            Event::Arena(a) => match a {
                ArenaEvent::Name(t) => {
                    if let ArenaTarget::Home(h) | ArenaTarget::ObjectArena(h) = t {
                        log.push(Access::Load(format!("_{}", h.0)));
                    }
                    log.push(Access::Arena(format!("{t:?}")));
                }
                ArenaEvent::Enter(r) => log.push(Access::Begin(format!("r{}", r.0))),
                ArenaEvent::Dynamic(l) => log.push(Access::Begin(format!("_{}", l.0))),
                ArenaEvent::Again { region, .. } => log.push(Access::Begin(format!("r{}", region.0))),
                ArenaEvent::End(r) => log.push(Access::End(format!("r{}", r.0))),
                ArenaEvent::Root(l) => {
                    log.push(Access::Load(format!("_{}", l.0)));
                    log.push(Access::Root(format!("_{}", l.0)));
                }
            },
            Event::Lease(op, when) => {
                let (question, holds) = condition(w, when);
                log.extend(question);
                if !holds {
                    continue;
                }
                match op {
                    LeaseOp::Link { to } => log.push(Access::Link(slot_path(to))),
                    LeaseOp::Unlink { of: what, .. } => log.push(Access::Unlink(of(what))),
                    LeaseOp::Move { from, to } => log.push(Access::Move(of(from), slot_path(to))),
                    LeaseOp::Root { slot } => log.push(Access::Root(slot_path(slot))),
                    LeaseOp::Register { slot, glue } => {
                        if let Slot::Place(p) = slot {
                            bases(p, &mut log);
                            // Registering the glue of an enum reads the handle of the object.
                            if matches!(glue, DropGlue::Enum(_)) {
                                log.push(Access::Load(path(p)));
                            }
                        }
                        log.push(Access::Register(slot_path(slot)));
                    }
                }
            }
            Event::Observe(o) => log.push(match o {
                ObserveEvent::Take(l) => Access::Store(format!("_{}", l.0), None),
                ObserveEvent::Register(l) => Access::Observe("register", format!("_{}", l.0)),
                ObserveEvent::Release(l) => Access::Observe("release", format!("_{}", l.0)),
            }),
            Event::Invoke { callee, args, hidden, .. } => log.push(Access::Call(
                match callee {
                    Callee::Named(n) => n.to_string(),
                    Callee::Value(v) => operand(v),
                },
                args.iter().map(operand).collect(),
                hidden.iter().map(|a| format!("{a:?}")).collect(),
            )),
            Event::Nothing(_) => {}
        }
    }
    log
}

/// What two logs of one instruction have to agree on: the reads in any order, the handles on the way and the questions once each, the effects in
/// the order given (`any_order`: for the aggregates of a `CopyInto`). The lowering of a `CopyInto` has its own order for every type, and the events claim none.
type Normal = (Vec<Access>, BTreeSet<Access>, Vec<Access>);

fn normal(log: &[Access], any_order: bool) -> Normal {
    let mut reads: Vec<Access> = log.iter().filter(|a| matches!(a, Access::Load(_) | Access::Arena(_))).cloned().collect();
    reads.sort();
    let once = log.iter().filter(|a| matches!(a, Access::Base(_) | Access::Asked(..))).cloned().collect();
    let mut effects: Vec<Access> = log.iter().filter(|a| !matches!(a, Access::Load(_) | Access::Arena(_) | Access::Base(_) | Access::Asked(..))).cloned().collect();
    // The aggregates come in any order among themselves; the store of the destination is after them all.
    if any_order {
        let aggregates = effects.iter().position(|a| matches!(a, Access::Store(..))).unwrap_or(effects.len());
        effects[..aggregates].sort();
    }
    (reads, once, effects)
}

/// The partial order of RFC 0009 section 3, which the log of the events and that of the lowering both have to keep. `bindings`: on an edge of a
/// `Match` the reads and writes of the bindings alternate.
fn out_of_order(log: &[Access], bindings: bool) -> Option<String> {
    let before = |i: usize, a: &Access| log[..i].contains(a);
    let mut unread: BTreeMap<&str, usize> = BTreeMap::new();
    let mut acted = false;
    for (i, a) in log.iter().enumerate() {
        match a {
            Access::Load(x) => {
                *unread.entry(x).or_default() += 1;
                // A slot of a buffer is not an operand of the instruction.
                if acted && !bindings && !x.contains('<') {
                    return Some(format!("{x} is read after an effect"));
                }
                continue;
            }
            Access::Base(_) | Access::Arena(_) | Access::Asked(..) | Access::Address(..) => continue,
            // Each value is read before it is written, once for each write of it.
            Access::Store(slot, Some(from)) if from != "const" => match unread.get_mut(from.as_str()) {
                Some(n) if *n > 0 => *n -= 1,
                _ => return Some(format!("{slot} is written from {from} before that is read")),
            },
            Access::Unlink(what) => {
                if let Some(slot) = what.strip_prefix("previous ") {
                    if !log[..i].iter().any(|x| matches!(x, Access::Store(s, _) if s == slot)) {
                        return Some(format!("what {slot} held is released before the new value is written"));
                    }
                    let link = Access::Link(slot.to_string());
                    if log.contains(&link) && !before(i, &link) {
                        return Some(format!("what {slot} held is released before the new value is linked"));
                    }
                }
                if let Some(given) = what.strip_prefix("value ") {
                    let late = log.iter().any(|x| {
                        matches!(x, Access::Store(slot, Some(from)) if from == given && log.contains(&Access::Link(slot.clone())) && !before(i, &Access::Link(slot.clone())))
                    });
                    if late {
                        return Some(format!("{given} is released before what was made from it is linked"));
                    }
                }
            }
            Access::Begin(region) if log[i..].contains(&Access::End(region.clone())) => return Some(format!("{region} is made again before it ends")),
            _ => {}
        }
        acted = true;
    }
    None
}

/// The differences between a lowering and the events that are no mistake, each with what it removes from one of the logs. A test shows that each
/// still happens.
fn allow(k: &StmtKind, w: &World, events: &mut Vec<Access>, lowered: &mut Vec<Access>) {
    let mut not_loaded = |o: &Operand, events: &mut Vec<Access>| {
        if let Some(at) = o.place().and_then(|p| events.iter().rposition(|a| *a == Access::Load(path(p)))) {
            events.remove(at);
        }
    };
    match k {
        // The MIR names `hi`, the lowering does not load it: the length is part of the type.
        StmtKind::Assign(_, Rvalue::Slice { hi, .. }) => not_loaded(hi, events),
        // A capture-less closure is a constant: its arena is named and nothing is allocated in it.
        StmtKind::Assign(_, Rvalue::Closure { captures, arena, .. }) if captures.is_empty() => {
            events.retain(|a| *a != Access::Arena(format!("{arena:?}")));
            if let ArenaTarget::Home(h) | ArenaTarget::ObjectArena(h) = arena {
                events.retain(|a| *a != Access::Load(format!("_{}", h.0)));
            }
        }
        // The receiver of a view only names what `mir::borrows` locks.
        StmtKind::Intrinsic { op: IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw, args, .. } => not_loaded(&args[0], events),
        // A drop of a slot that holds no `Ref` does nothing, and does not load the index the MIR names.
        StmtKind::Intrinsic { op: IntrinsicOp::SlotDrop, args, .. } if !w.ref_element => not_loaded(&args[1], events),
        // The count pins the control record around the release of its operand.
        StmtKind::Ref(RefOp::Count { .. }) => {
            assert_eq!(lowered.iter().filter(|a| **a == Access::Pin).count(), lowered.iter().filter(|a| **a == Access::Unpin).count(), "unbalanced pins");
            lowered.retain(|a| !matches!(a, Access::Pin | Access::Unpin));
        }
        _ => {}
    }
}

fn worlds() -> Vec<World> {
    (0..16).map(|n| World { ref_element: n & 1 != 0, clones_refs: n & 2 != 0, keeps_objects: n & 4 != 0, strong: n & 8 != 0 }).collect()
}

/// The worlds a statement can be in: a `SlotStore` without an arena stores no reference.
fn worlds_of(k: &StmtKind) -> Vec<World> {
    let plain = matches!(k, StmtKind::Intrinsic { op: IntrinsicOp::SlotStore, arena: None, .. });
    worlds().into_iter().filter(|w| !(plain && w.ref_element)).collect()
}

/// The intrinsics as the builder writes them and `buf_intrinsic` matches them: operands, destination and arena. `first` is the operand the instance
/// varies; the others are locals of their own, so that a log says which was taken.
fn intrinsics(first: &Operand, d: &Place, a: &ArenaTarget) -> Vec<StmtKind> {
    use IntrinsicOp::*;
    let (x, y) = (Operand::Copy(Place::local(l(30))), Operand::Copy(Place::local(l(31))));
    let one = || vec![first.clone()];
    let two = || vec![first.clone(), x.clone()];
    let three = || vec![first.clone(), x.clone(), y.clone()];
    let view = || vec![y.clone(), first.clone(), x.clone()];
    [
        (PrintInt, one(), false, false),
        (PrintlnInt, one(), false, false),
        (PrintStr, one(), false, false),
        (PrintlnStr, one(), false, false),
        (StringEq, two(), true, false),
        (Concat, two(), true, true),
        (StringFromUtf8, three(), true, true),
        (BufAlloc, two(), true, false),
        (BufEmpty, vec![], true, false),
        (BufCap, one(), true, false),
        (ArenaOf, vec![], true, true),
        (SlotLoad, two(), true, false),
        (SlotTake, two(), true, false),
        // With an arena for a `Ref` or text element, without one for any other.
        (SlotStore, three(), false, true),
        (SlotStore, three(), false, false),
        (SlotDrop, two(), false, false),
        (SlotView, view(), true, false),
        (SlotViewRw, view(), true, false),
        (BufGrow, two(), true, true),
        (SegGrow, one(), true, true),
    ]
    .into_iter()
    .map(|(op, args, dst, arena)| StmtKind::Intrinsic { dst: dst.then(|| d.clone()), op, args, arena: arena.then(|| a.clone()) })
    .collect()
}

/// One instance of every statement something lowers, as the builder writes it, every operand a place of its own.
fn lowered_of(s: &Place, o: &Operand, d: &Place, a: &ArenaTarget) -> Vec<StmtKind> {
    let (o2, o3) = (Operand::Copy(Place::local(l(30))), Operand::Copy(Place::local(l(31))));
    let mut out: Vec<StmtKind> = stmts(s, o, &o2, d, a, some_ty()).into_iter().filter(|k| access::lowered(k) && !matches!(k, StmtKind::Intrinsic { .. })).collect();
    for k in &mut out {
        if let StmtKind::Assign(_, Rvalue::Slice { hi, .. }) = k {
            *hi = o3.clone();
        }
    }
    out.extend(intrinsics(o, d, a));
    out
}

/// Every shape of the source and the destination.
fn lowered_stmts() -> Vec<StmtKind> {
    let mut out = vec![];
    let arena = ArenaTarget::ObjectArena(l(4));
    each_instance(|s, o, _, d, _| out.extend(lowered_of(s, o, d, &arena)));
    out
}

/// `None`: the logs agree and keep the order. Else what is wrong.
fn disagreement(k: &StmtKind, events: &[Event<'_>], w: &World) -> Option<String> {
    let (mut said, mut done) = (expected(events, w), access::stmt(k, w));
    let order = out_of_order(&said, false).or_else(|| out_of_order(&done, false));
    allow(k, w, &mut said, &mut done);
    let any_order = matches!(k, StmtKind::CopyInto { .. });
    let differs = (normal(&said, any_order) != normal(&done, any_order)).then(|| format!("events: {said:?}\n lowered: {done:?}"));
    order.or(differs).map(|what| format!("{k:?} in {w:?}\n {what}"))
}

fn events_of(k: &StmtKind) -> Vec<Event<'_>> {
    let mut v = vec![];
    k.events(&mut |e| v.push(e));
    v
}

#[test]
fn the_oracle_agrees_with_every_statement() {
    for k in lowered_stmts() {
        let events = events_of(&k);
        for w in worlds_of(&k) {
            if let Some(d) = disagreement(&k, &events, &w) {
                panic!("{d}");
            }
        }
    }
}

#[test]
fn the_oracle_agrees_with_every_edge() {
    product_terms(|t| {
        for edge in 0..t.edge_count().max(1) {
            let mut events = vec![];
            t.events(&mut |e| events.push(e));
            if edge < t.edge_count() {
                t.edge_events(edge, &mut |e| events.push(e));
            }
            let (said, done) = (expected(&events, &worlds()[0]), access::term(t, edge));
            let bindings = matches!(t, TermKind::Match { .. });
            assert_eq!(out_of_order(&said, bindings).or_else(|| out_of_order(&done, bindings)), None, "{t:?} on edge {edge}\n events: {said:?}");
            assert_eq!(normal(&said, false), normal(&done, false), "{t:?} on edge {edge}\n events: {said:?}\n lowered: {done:?}");
        }
    });
}

/// Every named difference happens: without it the logs differ.
#[test]
fn every_allowed_difference_is_one() {
    let mut seen = BTreeMap::new();
    for k in lowered_stmts() {
        let events = events_of(&k);
        let any_order = matches!(k, StmtKind::CopyInto { .. });
        for w in worlds_of(&k) {
            if normal(&expected(&events, &w), any_order) != normal(&access::stmt(&k, &w), any_order) {
                let what = match &k {
                    StmtKind::Assign(_, Rvalue::Slice { .. }) => "slice hi",
                    StmtKind::Assign(_, Rvalue::Closure { captures, .. }) if captures.is_empty() => "constant closure",
                    StmtKind::Intrinsic { op: IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw, .. } => "view receiver",
                    StmtKind::Intrinsic { op: IntrinsicOp::SlotDrop, .. } => "drop index",
                    StmtKind::Ref(RefOp::Count { .. }) => "count pins",
                    _ => panic!("{k:?}: a difference with no name"),
                };
                *seen.entry(what).or_insert(0) += 1;
            }
        }
    }
    assert_eq!(seen.keys().copied().collect::<Vec<_>>(), ["constant closure", "count pins", "drop index", "slice hi", "view receiver"]);
}

/// Events no log shows: nothing happens, or the dictionary names what the lowering never touches (the named differences).
fn shows_nothing(k: &StmtKind, e: &Event<'_>) -> bool {
    match (k, e) {
        (_, Event::Nothing(_)) => true,
        // Without an arena the slot can hold no `Ref`: its leases never happen, and another of them asks the same question.
        (StmtKind::Intrinsic { op: IntrinsicOp::SlotStore, arena: None, .. }, Event::Lease(..)) => true,
        (StmtKind::Assign(_, Rvalue::Slice { hi, .. }), Event::Read { from: Src::Op(o), .. } | Event::Consume { from: Src::Op(o), .. }) => std::ptr::eq(*o, hi),
        (StmtKind::Intrinsic { op: IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw, args, .. }, Event::Read { from: Src::Op(o), .. } | Event::Consume { from: Src::Op(o), .. }) => std::ptr::eq(*o, &args[0]),
        (StmtKind::Assign(_, Rvalue::Closure { captures, .. }), Event::Arena(ArenaEvent::Name(_))) => captures.is_empty(),
        _ => false,
    }
}

/// An event that changes something, so that its place in the sequence is part of what is claimed.
fn is_effect(e: &Event<'_>) -> bool {
    !matches!(e, Event::Read { .. } | Event::Consume { .. } | Event::Expose { .. } | Event::Nothing(_) | Event::Arena(ArenaEvent::Name(_)))
}

/// Every event matters to the oracle: without it some world disagrees, and two effects in a row cannot change places.
#[test]
fn a_missing_or_late_event_is_noticed() {
    let (s, d) = (place(1, vec![Proj::Field(0)]), place(2, vec![Proj::Field(1)]));
    for k in lowered_of(&s, &Operand::Move(s.clone()), &d, &ArenaTarget::ObjectArena(l(4))) {
        let events = events_of(&k);
        assert!(!events.is_empty(), "{k:?}");
        let noticed = |e: &[Event<'_>]| worlds_of(&k).iter().any(|w| disagreement(&k, e, w).is_some());
        for i in 0..events.len() {
            let mut without = events.clone();
            without.remove(i);
            assert_eq!(noticed(&without), !shows_nothing(&k, &events[i]), "{k:?}: without {:?}", events[i]);
        }
        for i in 1..events.len() {
            let (a, b) = (events[i - 1], events[i]);
            // The two ends of a condition never happen together, and the aggregates of a copy have no order.
            let exclusive = matches!((a, b), (Event::Lease(_, When::Strong(_)), Event::Lease(_, When::NotStrong(_))));
            let free = matches!((&k, a, b), (StmtKind::CopyInto { .. }, Event::Lease(..), Event::Lease(..)));
            if !is_effect(&a) || !is_effect(&b) || exclusive || free || shows_nothing(&k, &a) || shows_nothing(&k, &b) {
                continue;
            }
            let mut swapped = events.clone();
            swapped.swap(i - 1, i);
            assert!(noticed(&swapped), "{k:?}: nothing notices that {b:?} comes before {a:?}");
        }
    }
}

/// A new event or kind of write has to be classified by each consumer that judges memory by them: none of those has a catch-all arm.
#[test]
fn the_consumers_name_every_event_they_classify() {
    let consumers = [
        (include_str!("../lease.rs"), &["goes_to_target", "event_field_effect", "event_preserves_fields", "read_only_captures"][..]),
        (include_str!("../escape.rs"), &["does"][..]),
        (include_str!("../verify.rs"), &["stmt_takes"][..]),
        (include_str!("../plan/closures.rs"), &["copied"][..]),
    ];
    for (source, functions) in consumers {
        for name in functions {
            let from = source.find(&format!("fn {name}(")).unwrap_or_else(|| panic!("no `{name}`"));
            let body = &source[from..from + source[from..].find("\n}\n").expect("its end")];
            assert!(!body.contains("_ =>"), "`{name}` has a catch-all arm");
        }
    }
}

/// The dictionary takes every MIR variant and field by name, and allocates nothing.
#[test]
fn the_dictionary_has_no_wildcard_and_allocates_nothing() {
    let source = include_str!("../event.rs");
    let body = &source[..source.find("#[cfg(test)]").expect("the test modules")];
    for banned in ["_ =>", "{ ..", ", ..", "(..", ".. }", ".. )", "successors()", "vec!", "Vec<", ".clone()", "collect(", "format!", "Box::", "to_string", "to_vec", "to_owned"] {
        let lines: Vec<&str> = body.lines().filter(|line| !line.trim_start().starts_with("//") && line.contains(banned)).collect();
        assert!(lines.is_empty(), "`{banned}` in the dictionary: {lines:?}");
    }
    assert!(!include_str!("access.rs").lines().any(|line| line.starts_with("use") && line.contains("event")), "the oracle may not use the dictionary");
}

// --- the classifiers of the consumers against the ones they replace ---

const TYPED: &str = "class N { id: i32 }\nclass Holder {\n    n: N\n    i: i32\n}\n\
fun keep(h: &rw Holder, n: N, i: i32): i32 { return i }\n\
fun main(): i32 {\n    var h = Holder(N(1), 2)\n    return keep(&rw h, N(2), 3)\n}\n";

/// A body with enough locals for every instance, and the types to give the source and the destination: what a place is typed as decides which
/// field, if any, a write of it names.
pub(in crate::mir) fn typed(mut f: impl FnMut(&TyCtx, &crate::mir::Summaries, &Body)) {
    let mut c = crate::frontend::check(TYPED);
    assert!(c.is_ok(), "{:?}", c.diagnostics);
    let (hir, report) = (c.hir.take().unwrap(), c.report.take().unwrap());
    let mono = crate::mono::monomorphize(&hir, &mut c.tcx, &report).unwrap();
    let bodies = crate::mir::build::build_program(&mono, &c.tcx).unwrap();
    let sums = crate::mir::Summaries::of(&bodies, &c.tcx);
    let keep = bodies.iter().find(|b| b.name == "keep").unwrap();
    let types: Vec<TyId> = keep.locals.iter().filter(|d| d.kind == LocalKind::Arg).map(|d| d.ty).collect();
    assert_eq!(types.len(), 3, "a `&rw` class, a class and an integer");
    let mut body = keep.clone();
    body.locals.resize(40, body.locals[0].clone());
    body.env_modes = vec![CaptureMode::InPlace, CaptureMode::ByAddress];
    body.locals[1].kind = LocalKind::Arg;
    body.locals[2].kind = LocalKind::Arg;
    for &src in &types {
        for &dst in &types {
            (body.locals[1].ty, body.locals[2].ty) = (src, dst);
            f(&c.tcx, &sums, &body);
        }
    }
}

/// The product with every terminator also calling a callee the summaries know.
pub(in crate::mir) fn typed_product(mut stmt: impl FnMut(&StmtKind), mut term: impl FnMut(&TermKind)) {
    product_stmts(&mut stmt);
    product_terms(|t| {
        term(t);
        if let TermKind::Call { args, hidden, dest, target, ret_borrows, vec_method, ret_origin, callee: _ } = t.clone() {
            term(&TermKind::Call { callee: "keep".into(), args, hidden, dest, target, ret_borrows, vec_method, ret_origin });
        }
    });
}

#[test]
fn field_effects_are_what_they_were() {
    use crate::mir::lease::{stmt_field_effects, term_direct_field_effects, FieldEffects};
    let mut named = 0;
    typed(|tcx, sums, body| {
        typed_product(
            |k| {
                let now = stmt_field_effects(body, tcx, sums, k);
                named += usize::from(matches!(&now, FieldEffects::Known(fields) if !fields.is_empty()));
                assert_eq!(now, old::stmt_field_effects(body, tcx, sums, k), "{k:?}");
            },
            |t| assert_eq!(term_direct_field_effects(t, body, tcx, sums), old::term_direct_field_effects(t, body, tcx, sums), "{t:?}"),
        );
    });
    assert!(named > 0, "no instance writes a field the classifier can name");
}

#[test]
fn field_preservation_is_what_it_was() {
    use crate::mir::lease::{stmt_preserves_fields, term_preserves_fields};
    let (mut kept, mut lost) = (0, 0);
    typed(|_, sums, _| {
        assert!(sums.preserves_field_owners("keep"), "a callee that keeps fields");
        typed_product(
            |k| {
                let now = stmt_preserves_fields(k);
                *(if now { &mut kept } else { &mut lost }) += 1;
                assert_eq!(now, old::stmt_preserves_fields(k), "{k:?}");
            },
            |t| assert_eq!(term_preserves_fields(t, sums), old::term_preserves_fields(t, sums), "{t:?}"),
        );
    });
    assert!(kept > 0 && lost > 0);
}

#[test]
fn read_only_captures_are_what_they_were() {
    use crate::mir::lease::read_only_captures;
    let mut written = [0, 0];
    typed(|tcx, _, body| {
        let mut b = body.clone();
        let at = b.blocks.iter().flat_map(|k| &k.stmts).next().expect("a statement to take the span of").clone();
        let end = b.blocks.iter().find_map(|k| k.term.clone()).expect("a terminator");
        b.blocks.truncate(1);
        b.blocks[0] = Block { stmts: vec![at], term: Some(end) };
        let (idle, stay) = (StmtKind::CollectionSafepoint, TermKind::Return);
        let mut check = |b: &Body| {
            let now = read_only_captures(b, tcx);
            written.iter_mut().zip(&now).for_each(|(n, ro)| *n += usize::from(!ro));
            assert_eq!(now, old::read_only_captures(b, tcx), "{:?}", (&b.blocks[0].stmts[0].kind, &b.blocks[0].term));
        };
        product_stmts(|k| {
            (b.blocks[0].stmts[0].kind, b.blocks[0].term.as_mut().unwrap().kind) = (k.clone(), stay.clone());
            check(&b);
        });
        product_terms(|t| {
            (b.blocks[0].stmts[0].kind, b.blocks[0].term.as_mut().unwrap().kind) = (idle.clone(), t.clone());
            check(&b);
        });
    });
    assert!(written.iter().all(|n| *n > 0), "both captures are written by some instance: {written:?}");
}

#[test]
fn what_takes_a_lease_over_is_what_it_was() {
    use crate::mir::verify::{stmt_takes, term_takes};
    let mut taken = 0;
    typed_product(
        |k| {
            let now = stmt_takes(k);
            taken += now.len();
            assert_eq!(now, old::stmt_takes(k), "{k:?}");
        },
        |t| assert_eq!(term_takes(t), old::term_takes(t), "{t:?}"),
    );
    assert!(taken > 0);
}
