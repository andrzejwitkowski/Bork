//! Rehomes that only repeat the store right after them (#526).
//!
//! An assignment that converts an `ArenaRef` to a `Ref` is `t1 = clone r; t2 = rehome O, move t1; store slot, O, move t2`. The store makes the handle for `O` itself, so the
//! rehome classifies the same edge once more and takes a lease only to give it back. At the places [`redundant`] returns, codegen hands `t1` on as `t2`.
//!
//! The MIR is only read, and only after it has been verified: T1, Conf and the safepoint rules see the program as it is written. **What is not proven keeps its
//! rehome.** The proof that both sequences leave the same handle, the same arenas alive and the same work for the collector is `docs/mir/data/526/m0/PROOF.md`. It
//! needs all of these:
//!
//! 1. The three statements are adjacent.
//! 2. `t2` is a temporary that nothing else mentions.
//! 3. So is `t1`, and it is a clone of `r` or moved out of it: its lease belongs to the sequence.
//! 4. Both owners are the same arena.
//! 5. The slot is a place in an object, and not in `t1` or `t2` (that follows from 2 and 3). A variable as the slot was left out on purpose; the proof would hold.
//! 6. `r` is a local of this body, and each of its values was made for a lexical arena. Then it is `Strong`, `Weak` or `None`. A field may hold a handle without a
//!    lease (`Arena`), whose assignment would no longer start a generation.
//! 7. The slot is a `Ref`, `t1` an `ArenaRef`. The other way the slot may be left with an expired `Weak`.
//!
//! The cost is linear in the body: one look for the shape, and only if it is there, two passes that note for every local what the conditions ask.

use std::collections::HashSet;

use super::body::*;
use crate::ty::TyCtx;

#[cfg(test)]
thread_local! {
    /// Statements and terminators looked at, and locals settled.
    static VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline(always)]
fn visit() {
    #[cfg(test)]
    VISITS.set(VISITS.get() + 1);
}

/// `(block, statement)` of every rehome that meets all conditions.
pub fn redundant(body: &Body, tcx: &TyCtx) -> HashSet<(usize, usize)> {
    let mut places = Vec::new();
    for (b, block) in body.blocks.iter().enumerate() {
        for (i, three) in block.stmts.windows(3).enumerate() {
            visit();
            if let Some(locals) = repeats_the_store(body, tcx, &three[0], &three[1], &three[2]) {
                places.push(((b, i + 1), locals));
            }
        }
    }
    if places.is_empty() {
        return HashSet::new();
    }
    let facts = Facts::of(body, tcx);
    // A temporary is mentioned where it is written and where it is moved on, and nowhere else.
    places.into_iter().filter(|(_, (source, t1, t2))| facts.mentions(*t1) == 2 && facts.mentions(*t2) == 2 && facts.lexical[source.0 as usize]).map(|(at, _)| at).collect()
}

/// What the three statements show by themselves: `(r, t1, t2)`.
fn repeats_the_store(body: &Body, tcx: &TyCtx, take: &Statement, rehome: &Statement, store: &Statement) -> Option<(Local, Local, Local)> {
    let StmtKind::Ref(RefOp::Rehome { dst: t2, owner, value: Operand::Move(t1), adaptive: true, .. }) = &rehome.kind else { return None };
    let StmtKind::Ref(RefOp::Store { slot, owner: slot_owner, value: Operand::Move(stored), adaptive: true, .. }) = &store.kind else { return None };
    let source = match &take.kind {
        StmtKind::Ref(RefOp::Clone { dst, src: Operand::Copy(src) } | RefOp::MoveOut { dst, src }) if dst == t1 => src,
        _ => return None,
    };
    let temp = |p: &Place| p.is_bare() && body.local(p.local).is_some_and(|l| l.kind == LocalKind::Temp);
    let holds = stored == t2
        && temp(t2)
        && temp(t1)
        && !slot.is_bare()
        // `Current` is the arena of the statement's region.
        && owner == slot_owner
        && rehome.region == store.region
        && body.local(t1.local).is_some_and(|l| tcx.is_managed_ref(l.ty) && !tcx.is_adap_ref(l.ty));
    // If the source is a field, `Facts` has that read against the local.
    holds.then_some((source.local, t1.local, t2.local))
}

struct Facts {
    mentions: Vec<u32>,
    /// Named reference locals of this body of which every handle they ever hold was made for a lexical arena, or is `None`. Anything that is not known to be harmless
    /// counts against a local.
    lexical: Vec<bool>,
}

/// What one statement says about a local that it reads or writes.
enum Says {
    Harmless,
    /// Harmless if the other local is `lexical`.
    As(Local),
    Unknown,
}

impl Facts {
    fn of(body: &Body, tcx: &TyCtx) -> Facts {
        let n = body.locals.len();
        // Parameters and captures are `Arg`: their first value comes from outside.
        let named: Vec<bool> = body.locals.iter().map(|d| matches!(d.kind, LocalKind::Val | LocalKind::Var) && tcx.is_managed_ref(d.ty)).collect();
        let (mut mentions, mut assigned) = (vec![0; n], vec![false; n]);
        for s in body.blocks.iter().flat_map(|b| &b.stmts) {
            visit();
            s.kind.walk(&mut |u| locals_of(&u, &mut |l| mentions[l.0 as usize] += 1));
            if let StmtKind::Assign(p, _) = &s.kind {
                assigned[p.local.0 as usize] |= p.is_bare();
            }
        }
        // `Current` and a region are arenas of this body's regions, or the caller's `Current`. The home of a named reference local is the arena of the region it
        // is assigned in (`lower::ref_homes`).
        let is_lexical = |arena: &ArenaTarget| match arena {
            ArenaTarget::Current | ArenaTarget::Region(_) => true,
            ArenaTarget::Home(x) => named[x.0 as usize] && assigned[x.0 as usize],
            _ => false,
        };
        // Per local: is something against it, how many others does it wait for, who waits for it. A named local needs no definition, a temporary does.
        let (mut against, mut waits, mut waiting) = (vec![false; n], vec![0u32; n], vec![Vec::new(); n]);
        let mut made = named.clone();
        for b in &body.blocks {
            for s in &b.stmts {
                visit();
                s.kind.walk(&mut |u| {
                    let writes = matches!(u, Use::Def(_) | Use::Local(_));
                    if matches!(u, Use::Arena(ArenaTarget::Home(_))) {
                        return; // Naming its home neither reads nor writes a local.
                    }
                    locals_of(&u, &mut |l| {
                        let i = l.0 as usize;
                        let says = if named[i] {
                            of_named(&s.kind, l, &is_lexical)
                        } else if writes {
                            made[i] = true;
                            of_temporary(&s.kind, &is_lexical)
                        } else {
                            Says::Harmless
                        };
                        match says {
                            Says::Harmless => {}
                            // A named local is filled from a temporary, a temporary from a named local.
                            Says::As(other) if named[other.0 as usize] != named[i] => {
                                waits[i] += 1;
                                waiting[other.0 as usize].push(l);
                            }
                            Says::As(_) | Says::Unknown => against[i] = true,
                        }
                    });
                });
            }
            if let Some(t) = &b.term {
                visit();
                t.kind.walk(&mut |u| {
                    let writes = matches!(u, Use::Def(_) | Use::Local(_));
                    let home = matches!(u, Use::Arena(ArenaTarget::Home(_)));
                    locals_of(&u, &mut |l| {
                        mentions[l.0 as usize] += 1;
                        against[l.0 as usize] |= !home && (named[l.0 as usize] || writes);
                    });
                });
            }
        }
        // From the locals and temporaries that wait for nobody to those that wait for them. Who waits in a circle is never reached.
        let mut lexical = vec![false; n];
        let mut ready: Vec<usize> = (0..n).filter(|&i| made[i] && !against[i] && waits[i] == 0).collect();
        while let Some(i) = ready.pop() {
            visit();
            lexical[i] = named[i];
            for l in std::mem::take(&mut waiting[i]) {
                let w = l.0 as usize;
                waits[w] -= 1;
                if waits[w] == 0 && !against[w] {
                    ready.push(w);
                }
            }
        }
        Facts { mentions, lexical }
    }

    fn mentions(&self, l: Local) -> u32 {
        self.mentions[l.0 as usize]
    }
}

fn of_named(s: &StmtKind, l: Local, is_lexical: &impl Fn(&ArenaTarget) -> bool) -> Says {
    let is_l = |p: &Place| p.is_bare() && p.local == l;
    let harmless = match s {
        StmtKind::Assign(dst, Rvalue::Use(Operand::Move(t))) if is_l(dst) && t.is_bare() && t.local != l => return Says::As(t.local),
        StmtKind::Assign(dst, Rvalue::Use(Operand::Const(Const::None))) => is_l(dst),
        // The store makes the handle for the owner it names, whatever is stored.
        StmtKind::Ref(RefOp::Store { slot, owner, .. }) => is_l(slot) && is_lexical(owner),
        StmtKind::Ref(RefOp::Clone { dst, src: Operand::Copy(src) } | RefOp::MoveOut { dst, src }) => is_l(src) && !is_l(dst),
        StmtKind::RegisterDrop { place, .. } => is_l(place),
        _ => false,
    };
    if harmless { Says::Harmless } else { Says::Unknown }
}

fn of_temporary(s: &StmtKind, is_lexical: &impl Fn(&ArenaTarget) -> bool) -> Says {
    match s {
        StmtKind::Ref(RefOp::Create { source: owner, .. } | RefOp::Rehome { owner, .. }) if is_lexical(owner) => Says::Harmless,
        StmtKind::Ref(RefOp::Clone { src: Operand::Copy(src), .. } | RefOp::MoveOut { src, .. }) if src.is_bare() => Says::As(src.local),
        _ => Says::Unknown,
    }
}

/// Every local that `u` names, those in an index included.
fn locals_of(u: &Use, f: &mut dyn FnMut(Local)) {
    fn in_place(p: &Place, f: &mut dyn FnMut(Local)) {
        f(p.local);
        for x in &p.proj {
            if let Proj::Index(i) = x {
                i.place().into_iter().for_each(|p| in_place(p, f));
            }
        }
    }
    match u {
        Use::Def(p) | Use::Read(p) | Use::Consume(p) => in_place(p, f),
        Use::Op(o) => o.place().into_iter().for_each(|p| in_place(p, f)),
        Use::Arena(ArenaTarget::Home(x) | ArenaTarget::ObjectArena(x)) | Use::Local(x) => f(*x),
        Use::Arena(ArenaTarget::Fresh(n)) => f(Local(*n)),
        Use::Arena(_) | Use::Region(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NODE: &str = "class Node {\n id: i32\n peer: Ref<Node>\n plain: ArenaRef<Node>\n}\n";
    /// `ar` and `br` are views of the nodes behind `a: ArenaRef` and `b: Ref`.
    const ASSIGN: &str = "br.peer = a";

    fn bodies(source: &str) -> (Vec<Body>, TyCtx) {
        let checked = crate::frontend::check(source);
        assert!(checked.is_ok(), "{:?}\n{source}", checked.diagnostics);
        let mut tcx = checked.tcx.clone();
        let mono = crate::mono::monomorphize(checked.hir.as_ref().unwrap(), &mut tcx, checked.report.as_ref().unwrap()).unwrap();
        (crate::mir::build::build_program(&mono, &tcx).unwrap(), tcx)
    }

    fn main_with(assignment: &str) -> (Body, TyCtx) {
        let (bodies, tcx) = bodies(&format!("{NODE}fun make(): ArenaRef<Node> {{\n val n: ArenaRef<Node> = Node(9, None, None)\n return n\n}}\nfun main(): i32 {{\n val a: ArenaRef<Node> = Node(1, None, None)\n val b: Ref<Node> = Node(2, None, None)\n if val ar = a {{\n if val br = b {{\n {assignment}\n }}\n }}\n return 0\n}}\n"));
        (bodies.into_iter().find(|b| b.name == "main").unwrap(), tcx)
    }

    /// The places found, and how many rehomes go into a store at all.
    fn found(body: &Body, tcx: &TyCtx) -> (usize, usize) {
        let stmts = body.blocks.iter().flat_map(|b| &b.stmts);
        let stored: HashSet<Local> = stmts.clone().filter_map(|s| match &s.kind { StmtKind::Ref(RefOp::Store { value, .. }) => value.place().map(|p| p.local), _ => None }).collect();
        let all = stmts.filter(|s| matches!(&s.kind, StmtKind::Ref(RefOp::Rehome { dst, .. }) if stored.contains(&dst.local))).count();
        let places = redundant(body, tcx);
        for &(b, i) in &places {
            assert!(matches!(body.blocks[b].stmts[i].kind, StmtKind::Ref(RefOp::Rehome { .. })), "{:?}", body.blocks[b].stmts[i].kind);
        }
        (places.len(), all)
    }

    fn in_main(assignment: &str) -> (usize, usize) {
        let (body, tcx) = main_with(assignment);
        found(&body, &tcx)
    }

    #[test]
    fn a_local_of_a_lexical_arena_is_handed_on() {
        for assignment in [
            ASSIGN,
            "br.peer = a\n br.peer = a",
            // Moved out of the local, with its lease.
            "val c: ArenaRef<Node> = Node(3, None, None)\n br.peer = move c",
            // A variable: `None`, then values that `Store` makes for its own arena.
            "var c: ArenaRef<Node> = None\n var i = 0\n while (i < 3) {\n br.peer = c\n c = a\n i = i + 1\n }",
            // Converted for the current arena first.
            "val c: ArenaRef<Node> = b\n br.peer = c",
            // Filled from another such local.
            "val c: ArenaRef<Node> = a\n val d: ArenaRef<Node> = c\n br.peer = d",
        ] {
            let (found, all) = in_main(assignment);
            assert!(found == all && all > 0, "{assignment}: {found} of {all}");
        }
    }

    #[test]
    fn other_sources_keep_their_rehome() {
        for assignment in [
            // A field may hold a handle without a lease (`docs/mir/data/526/m0/COUNTEREXAMPLES.md`), and a local filled from it holds the same one.
            "br.peer = ar.plain",
            "val c: ArenaRef<Node> = ar.plain\n br.peer = c",
            "var c: ArenaRef<Node> = a\n c = ar.plain\n br.peer = c",
            // The result of a call.
            "val c = make()\n br.peer = c",
        ] {
            let (found, all) = in_main(assignment);
            // A variable is written by `Store`, which makes the handle for the variable, whatever is stored.
            let expected = usize::from(assignment.starts_with("var"));
            assert!((found, all) == (expected, 1), "{assignment}: {found} of {all}");
        }
        // A parameter: the handle was made by the caller.
        let (bodies, tcx) = bodies(&format!("{NODE}fun link(x: Ref<Node>, y: ArenaRef<Node>) {{\n if val xr = x {{\n xr.peer = y\n }}\n}}\nfun main() {{\n val a: ArenaRef<Node> = Node(1, None, None)\n val b: Ref<Node> = Node(2, None, None)\n link(b, a)\n}}\n"));
        assert_eq!(found(bodies.iter().find(|b| b.name == "link").unwrap(), &tcx), (0, 1));
    }

    #[test]
    fn the_plain_class_a_variable_and_what_is_not_adjacent_keep_their_rehome() {
        // `Ref` -> `ArenaRef`: the slot may get a `Weak`, and the last lease goes elsewhere.
        assert_eq!(in_main("br.plain = b"), (0, 1));
        // The new object is allocated between the rehome and the store.
        assert_eq!(in_main("val c: Ref<Node> = Node(3, a, None)"), (0, 1));
        // A variable is the slot, not a place in an object: out of scope.
        assert_eq!(in_main("var x: Ref<Node> = None\n x = a"), (0, 1));
        // No conversion, no rehome.
        assert_eq!(in_main("val c: Ref<Node> = Node(3, None, None)\n br.peer = move c"), (0, 0));
    }

    /// Breaks one condition of a place that qualifies.
    #[test]
    fn every_condition_is_needed() {
        type Edit<'a> = Box<dyn Fn(&mut Body) + 'a>;
        let (body, tcx) = main_with(ASSIGN);
        let &(b, i) = redundant(&body, &tcx).iter().next().expect("the unchanged body has a place");
        let StmtKind::Ref(RefOp::Rehome { dst, owner, value: Operand::Move(taken), .. }) = body.blocks[b].stmts[i].kind.clone() else { panic!() };
        let source = match &body.blocks[b].stmts[i - 1].kind { StmtKind::Ref(RefOp::Clone { src: Operand::Copy(p), .. }) => p.local, other => panic!("{other:?}") };
        let (t1, t2) = (taken.local, dst.local);
        // What the source was filled from.
        let behind = body.blocks.iter().flat_map(|k| &k.stmts).find_map(|s| match &s.kind { StmtKind::Assign(d, Rvalue::Use(Operand::Move(t))) if d.local == source => Some(t.local), _ => None }).unwrap();
        let call = |dest: Local| -> Edit { Box::new(move |x: &mut Body| if let Some(Terminator { kind, .. }) = &mut x.blocks[b].term { *kind = TermKind::Call { callee: "f".into(), args: vec![], hidden: vec![], dest: Place::local(dest), target: None, ret_borrows: vec![], vec_method: None, ret_origin: RetOrigin::Unknown } }) };
        let like = |body: &Body, kind| Statement { kind, ..body.blocks[b].stmts[i].clone() };
        let int = body.locals[0].ty;
        let other_region = RegionId(0);
        assert_ne!(body.blocks[b].stmts[i].region, other_region);
        let add = |at: usize, kind: StmtKind| -> Edit { Box::new(move |x: &mut Body| { let s = like(x, kind.clone()); x.blocks[b].stmts.insert(at, s) }) };
        let store = |f: fn(&mut RefOp, Local, Local)| -> Edit { Box::new(move |x: &mut Body| { let StmtKind::Ref(op) = &mut x.blocks[b].stmts[i + 1].kind else { panic!() }; f(op, t1, t2) }) };
        let rehome = |f: fn(&mut RefOp)| -> Edit { Box::new(move |x: &mut Body| { let StmtKind::Ref(op) = &mut x.blocks[b].stmts[i].kind else { panic!() }; f(op) }) };
        let reads = |l: Local| StmtKind::Ref(RefOp::IsNone { dst: Place::local(Local(0)), value: Operand::Copy(Place::local(l)) });
        let end = body.blocks[b].stmts.len();
        let edits: Vec<(&str, Edit)> = vec![
            ("a safepoint between", add(i + 1, StmtKind::CollectionSafepoint)),
            ("anything between the clone and the rehome", add(i, StmtKind::StorageLive(Local(0)))),
            ("t2 is read again", add(end, reads(t2))),
            ("t2 is read by the terminator", Box::new(move |x| if let Some(t) = &mut x.blocks[b].term { t.kind = TermKind::Switch { value: Operand::Copy(Place::local(t2)), cases: vec![], otherwise: BlockId(0) } })),
            ("t2 is written before", add(0, StmtKind::Assign(Place::local(t2), Rvalue::Use(Operand::Const(Const::None))))),
            ("t2 is no temporary", Box::new(move |x| x.locals[t2.0 as usize].kind = LocalKind::Val)),
            ("something else is stored", store(|op, t1, _| if let RefOp::Store { value, .. } = op { *value = Operand::Move(Place::local(t1)) })),
            ("another value is stored, t2 is read later", Box::new(move |x| {
                let StmtKind::Ref(RefOp::Store { value, .. }) = &mut x.blocks[b].stmts[i + 1].kind else { panic!() };
                *value = Operand::Move(Place::local(Local(0)));
                let s = like(x, reads(t2));
                x.blocks[b].stmts.push(s);
            })),
            ("another value was taken, t1 is older", Box::new(move |x| {
                let StmtKind::Ref(RefOp::Clone { dst, .. }) = &mut x.blocks[b].stmts[i - 1].kind else { panic!() };
                *dst = Place::local(Local(0));
                let s = like(x, StmtKind::Assign(Place::local(t1), Rvalue::Use(Operand::Const(Const::None))));
                x.blocks[0].stmts.insert(0, s);
            })),
            ("t2 is copied into the store", store(|op, _, t2| if let RefOp::Store { value, .. } = op { *value = Operand::Copy(Place::local(t2)) })),
            ("t1 is read again", add(end, reads(t1))),
            ("t1 is no temporary", Box::new(move |x| x.locals[t1.0 as usize].kind = LocalKind::Var)),
            ("t1 is copied into the rehome", rehome(|op| if let RefOp::Rehome { value, .. } = op { let Operand::Move(p) = value.clone() else { panic!() }; *value = Operand::Copy(p) })),
            ("t1 is not taken from a local", Box::new(move |x| x.blocks[b].stmts[i - 1].kind = StmtKind::Assign(Place::local(t1), Rvalue::Use(Operand::Const(Const::None))))),
            ("another owner", store(|op, _, _| if let RefOp::Store { owner, .. } = op { *owner = ArenaTarget::Root })),
            ("`current` of another region", Box::new(move |x| { x.blocks[b].stmts[i + 1].region = other_region })),
            ("the slot is a variable", store(|op, _, _| if let RefOp::Store { slot, .. } = op { slot.proj.clear() })),
            ("the slot is in t1", store(|op, t1, _| if let RefOp::Store { slot, .. } = op { slot.local = t1 })),
            ("the slot is in t2", store(|op, _, t2| if let RefOp::Store { slot, .. } = op { slot.local = t2 })),
            ("a plain rehome", rehome(|op| if let RefOp::Rehome { adaptive, .. } = op { *adaptive = false })),
            ("a plain store", store(|op, _, _| if let RefOp::Store { adaptive, .. } = op { *adaptive = false })),
            ("t1 is adaptive itself", Box::new(move |x| x.locals[t1.0 as usize].ty = x.locals[t2.0 as usize].ty)),
            ("t1 is no reference", Box::new(move |x| x.locals[t1.0 as usize].ty = int)),
            ("the source is a parameter", Box::new(move |x| x.locals[source.0 as usize].kind = LocalKind::Arg)),
            ("the source is the temporary that a local was filled from", Box::new(move |x| if let StmtKind::Ref(RefOp::Clone { src, .. }) = &mut x.blocks[b].stmts[i - 1].kind { *src = Operand::Copy(Place::local(behind)) })),
            ("the source is a temporary", Box::new(move |x| x.locals[source.0 as usize].kind = LocalKind::Temp)),
            ("the source is borrowed", add(0, StmtKind::Borrow { dst: Place::local(Local(0)), src: Place::local(source), rw: true })),
            ("the source is captured", add(0, StmtKind::Assign(Place::local(Local(0)), Rvalue::Closure { function: "f".into(), captures: vec![Operand::Copy(Place::local(source))], modes: vec![crate::hir::CaptureMode::ByAddress], owned_refs: vec![false], arena: ArenaTarget::Current }))),
            ("the source is written by a call", call(source)),
            ("one of two values of the source is unknown", Box::new(move |x| {
                let (t3, unknown) = (Local(x.locals.len() as u32), Local(x.locals.len() as u32 + 1));
                x.locals.extend([x.locals[t1.0 as usize].clone(), LocalDecl { kind: LocalKind::Arg, ..x.locals[source.0 as usize].clone() }]);
                for kind in [StmtKind::Assign(Place::local(source), Rvalue::Use(Operand::Move(Place::local(t3)))), StmtKind::Ref(RefOp::Clone { dst: Place::local(t3), src: Operand::Copy(Place::local(unknown)) })] {
                    let s = like(x, kind);
                    x.blocks[0].stmts.insert(0, s);
                }
            })),
            ("what the source is filled from is written by a call too", call(behind)),
            ("nothing says what the source is filled from", Box::new(move |x| for s in x.blocks.iter_mut().flat_map(|k| &mut k.stmts) { if matches!(&s.kind, StmtKind::Ref(RefOp::Create { dst, .. }) if dst.local == behind) { s.kind = StmtKind::CollectionSafepoint } })),
            ("the source is made for an object's arena", Box::new(move |x| for s in x.blocks.iter_mut().flat_map(|k| &mut k.stmts) { if let StmtKind::Ref(RefOp::Create { source, .. }) = &mut s.kind { *source = ArenaTarget::ObjectArena(t1) } })),
            ("the source is made for the result", Box::new(move |x| for s in x.blocks.iter_mut().flat_map(|k| &mut k.stmts) { if let StmtKind::Ref(RefOp::Create { source, .. }) = &mut s.kind { *source = ArenaTarget::ResultSink } })),
        ];
        for (what, edit) in edits {
            let mut broken = body.clone();
            edit(&mut broken);
            assert!(broken != body, "{what}: nothing changed");
            assert!(redundant(&broken, &tcx).is_empty(), "{what}: the rehome would go");
        }
        assert!(matches!(owner, ArenaTarget::ObjectArena(_)), "{owner:?}");
    }

    /// `n` more assignments in the block of the first one. `chain`: each has a local of its own, copied from the one before it. `field`: the source is a field, so
    /// none qualifies. `stores`: no conversion at all.
    fn scaled(n: usize, shape: &str) -> (Body, TyCtx) {
        let (mut body, tcx) = main_with(ASSIGN);
        let &(b, i) = redundant(&body, &tcx).iter().next().unwrap();
        let three: Vec<Statement> = body.blocks[b].stmts[i - 1..=i + 1].to_vec();
        let StmtKind::Ref(RefOp::Clone { dst: t1, src: Operand::Copy(source) }) = three[0].kind.clone() else { panic!() };
        let StmtKind::Ref(RefOp::Rehome { dst: t2, .. }) = three[1].kind.clone() else { panic!() };
        let fresh = |body: &mut Body, like: Local| {
            body.locals.push(body.locals[like.0 as usize].clone());
            Place::local(Local(body.locals.len() as u32 - 1))
        };
        let (mut more, mut from) = (Vec::with_capacity(6 * n), source.clone());
        for _ in 0..n {
            let mut push = |kind| more.push(Statement { kind, ..three[0].clone() });
            if shape == "chain" {
                let (t, c) = (fresh(&mut body, t1.local), fresh(&mut body, source.local));
                push(StmtKind::Ref(RefOp::Clone { dst: t.clone(), src: Operand::Copy(from) }));
                push(StmtKind::Assign(c.clone(), Rvalue::Use(Operand::Move(t))));
                push(StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: c.clone(), glue: DropGlue::RefSlot });
                from = c;
            }
            let (x, y) = (fresh(&mut body, t1.local), fresh(&mut body, t2.local));
            let mut src = from.clone();
            if shape == "field" {
                src.proj.push(Proj::Field(2));
            }
            push(StmtKind::Ref(RefOp::Clone { dst: x.clone(), src: Operand::Copy(src) }));
            let StmtKind::Ref(RefOp::Rehome { owner, adaptive, .. }) = three[1].kind.clone() else { panic!() };
            let StmtKind::Ref(RefOp::Store { slot, fresh, .. }) = three[2].kind.clone() else { panic!() };
            let stored = if shape == "stores" { x } else {
                push(StmtKind::Ref(RefOp::Rehome { dst: y.clone(), owner: owner.clone(), value: Operand::Move(x), adaptive, keep: false }));
                y
            };
            push(StmtKind::Ref(RefOp::Store { slot, owner, value: Operand::Move(stored), fresh, adaptive }));
        }
        let at = i + 2;
        body.blocks[b].stmts.splice(at..at, more);
        (body, tcx)
    }

    /// The work is counted, not timed. A search of the whole body for every place took 53 seconds for a chain of 1000 locals.
    #[test]
    fn the_work_is_linear_in_the_body() {
        for (shape, places) in [("one source", true), ("chain", true), ("field", false), ("stores", true)] {
            for n in [100, 1000, 10_000] {
                let (body, tcx) = scaled(n, shape);
                let size: usize = body.blocks.iter().map(|b| b.stmts.len() + 1).sum::<usize>() + body.locals.len();
                VISITS.set(0);
                let time = std::time::Instant::now();
                let found = redundant(&body, &tcx).len();
                let (time, visits) = (time.elapsed(), VISITS.get());
                eprintln!("{shape} {n}: {size} statements and locals, {found} places, {visits} visits, {time:?}");
                // The first assignment always qualifies, unless a field of its source is read.
                assert_eq!(found, usize::from(places) + if matches!(shape, "one source" | "chain") { n } else { 0 }, "{shape} {n}");
                assert!(visits <= 4 * size, "{shape} {n}: {visits} visits for {size} statements and locals");
            }
        }
        // Without a rehome before a store the facts are not even gathered.
        let (mut body, tcx) = scaled(1000, "stores");
        body.blocks.iter_mut().for_each(|b| b.stmts.retain(|s| !matches!(s.kind, StmtKind::Ref(RefOp::Rehome { .. }))));
        VISITS.set(0);
        assert!(redundant(&body, &tcx).is_empty());
        assert!(VISITS.get() <= body.blocks.iter().map(|b| b.stmts.len()).sum());
    }
}
