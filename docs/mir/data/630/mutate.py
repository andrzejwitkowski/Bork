#!/usr/bin/env python3
"""#630: each mutation breaks one rule of the holder placement and has to turn the named test red.

Run in a clean worktree, as one guarded job: `scripts/guarded.sh python3 docs/mir/data/630/mutate.py [number..]`.
The rules of a verdict are those of `docs/mir/data/565/mutate.py`, which this imports: only `caught` counts, and a mutant
listed with a reason is equivalent."""
import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1] / "565"))
import mutate  # noqa: E402

PASS = "src/mir/plan/together.rs"
PLAN = "src/mir/plan.rs"
OWN = "src/mir/build/own.rs"


def unit(name):
    return mutate.CARGO + ["--lib", f"mir::plan::together::tests::{name}"], {}, name


def contents(name):
    return mutate.CARGO + ["--test", "object_contents", name], {}, name


GROUPS = contents("the_planner_groups_only_what_the_conditions_allow")
RUNS = contents("every_program_with_a_group_runs_under_every_collector")
EVENTS = unit("a_mention_that_nothing_accounts_for_refuses_the_group")
LINEAR = unit("the_pass_is_linear_also_where_it_refuses")

MUTATIONS = [
    # The numbers of plan section 12.4.
    ("1: no group at all", PASS, "    for f in &found {\n        accept(", "    for f in found.iter().take(0) {\n        accept(", RUNS),
    ("2: the captured object is left out of the arena", PASS,
     "!matches!(r.kind, Kind::Free) {\n            of[i]", "!matches!(r.kind, Kind::Free | Kind::Object) {\n            of[i]",
     contents("the_holder_its_environment_and_what_it_captured_share_one_arena")),
    ("3: what a member is built from goes to the group arena", OWN,
     "let own = holder != e.id || b.tcx.is_callable(field.ty);", "let own = holder == e.id && b.tcx.is_callable(field.ty);",
     contents("what_a_member_is_built_from_stays_where_it_was")),
    ("4: the captures of a literal in the holder are taken at the group arena", OWN,
     "let own = holder != e.id || b.tcx.is_callable(field.ty);", "let own = holder != e.id;", RUNS),
    ("5: a closure argument of the holder is built at the group arena", OWN,
     "let own = holder != e.id || b.tcx.is_callable(field.ty);", "let own = holder != e.id;",
     contents("a_member_handed_to_its_holder_is_not_copied")),
    ("6: another argument of the holder keeps the sink from before", OWN,
     "let own = holder != e.id || b.tcx.is_callable(field.ty);", "let own = true;",
     contents("what_else_a_holder_takes_is_made_in_its_arena")),
    ("7: the construct around an opening is ignored", PASS,
     "let mut ok = !r.bad && opening.is_some_and(|(_, o)| o.block.0 as usize == r.at.0 && (!holder || o.within.is_none()));",
     "let mut ok = !r.bad && opening.is_some_and(|(_, o)| o.block.0 as usize == r.at.0);", GROUPS),
    ("8: the block of an opening is not compared with that of the allocation", PASS,
     "opening.is_some_and(|(_, o)| o.block.0 as usize == r.at.0 && (!holder || o.within.is_none()))",
     "opening.is_some_and(|(_, o)| !holder || o.within.is_none())", GROUPS,
     "the members of a group are in the block of the holder's allocation, and `run` refuses a holder whose first opening is "
     "before the run of openings of one block that ends at its own: so every opening from `first` to the holder is in one block. "
     "A literal opened after the holder's own opening and in another block than it can only capture what was made before the "
     "construct, in an earlier block, which the members' blocks refuse; with no such capture `first` is the holder and nothing moves"),
    ("9a: no barrier after a group", PASS, "                barrier = f.records[h].first.0 + 1;\n", "", RUNS),
    ("9b: the barrier after a group is at its first member", PASS,
     "barrier = f.records[h].first.0 + 1;", "barrier = f.records[h].first.0;", GROUPS,
     "the first opening of two groups is never the same one: a member has one consumer"),
    ("10a: a group is rooted in the current region", OWN,
     "let owner = if self.abi.result_sink { ArenaTarget::ResultSink } else { self.sink.clone() };\n        let (arena, root)",
     "let owner = ArenaTarget::Current;\n        let (arena, root)",
     contents("the_holder_its_environment_and_what_it_captured_share_one_arena")),
    ("10b: a group is rooted in the result sink", OWN,
     "let owner = if self.abi.result_sink { ArenaTarget::ResultSink } else { self.sink.clone() };\n        let (arena, root)",
     "let owner = ArenaTarget::ResultSink;\n        let (arena, root)", RUNS),
    ("11a: the group arena is not forgotten at its holder", OWN, "        self.opened.remove(&e.id);\n", "", RUNS),
    ("11b: the group arena is forgotten before the arguments of the holder", OWN,
     "        self.note_held(fields, &class.fields);\n        let ops = self.with_sink(arena.clone(), |b| {\n            b.arguments_of(e.id, |b| match together {",
     "        self.note_held(fields, &class.fields);\n        self.opened.remove(&e.id);\n        let ops = self.with_sink(arena.clone(), |b| {\n            b.arguments_of(e.id, |b| match together {", RUNS),
    ("12: consumers are counted by name, not by time", PASS, "records[member].consumers += 1;", "records[member].consumers = 1;", GROUPS),
    ("13a: the address of a variable is an ordinary mention", PASS,
     "Event::Expose { capture, function: _, index: _, home: _ } => capture.place().into_iter().for_each(|p| lost(p.local)),",
     "Event::Expose { capture, function: _, index: _, home: _ } => pending.extend(capture.place().and_then(|p| of_place(p).map(|i| (i, p)))),",
     EVENTS, "the literal then captures by address, and W4 refuses it by its modes (13b)"),
    ("13b: a literal may capture by address", PASS,
     "modes.iter().all(|m| matches!(m, CaptureMode::ByValue | CaptureMode::InPlace))", "true", EVENTS),
    ("14a: a call takes its arguments too", PASS,
     "Event::Invoke { callee, args: _, hidden: _, dest: _ } => {\n", "Event::Invoke { callee, args, hidden: _, dest: _ } => {\n                args.iter().filter_map(Operand::place).for_each(|p| cancel(pending, p));\n", EVENTS),
    ("14b: naming the arena of a member is no mention", PASS,
     "Event::Arena(ArenaEvent::Name(ArenaTarget::Home(l) | ArenaTarget::ObjectArena(l))) => lost(*l),", "", EVENTS),
    ("15a: a write through another name of the holder is its construct", PASS,
     "                if let (Some(s), Some(callee)) = (source, callee) {\n",
     "                if let Some(&h) = handed_on(from).and_then(|s| f.holders.get(&s.local)) {\n                    f.holders.insert(to.local, h);\n                }\n                if let (Some(s), Some(callee)) = (source, callee) {\n",
     GROUPS, "the construct fills every closure field first, so any later write of one is a second write of it (15b)"),
    ("15b: a closure field may be filled twice", PASS, "if !filled.insert(field) {", "if !(filled.insert(field) || true) {", EVENTS),
    ("16: a value behind a dereference is read as a scalar", PASS,
     "scan(events, |p| if p.is_deref_only() { named(p.local) } else { None }, named, &mut pending, &mut |r| spoiled.push(r));",
     "scan(events, |p| if p.is_bare() { named(p.local) } else { None }, named, &mut pending, &mut |r| spoiled.push(r));", EVENTS),
    ("17a: captured text is a scalar", PASS, "!local(c).is_some_and(|t| tcx.is_trivially_copy(t))",
     "!local(c).is_some_and(|t| tcx.is_trivially_copy(t) || tcx.is_string(t))", GROUPS),
    ("17b: a captured reference is a scalar", PASS, "!local(c).is_some_and(|t| tcx.is_trivially_copy(t))",
     "!local(c).is_some_and(|t| tcx.is_trivially_copy(t) || tcx.is_managed_ref(t))", GROUPS),
    ("17c: an object with text is a member", PASS, "fields.iter().all(|t| tcx.is_trivially_copy(*t))",
     "fields.iter().all(|t| tcx.is_trivially_copy(*t) || tcx.is_string(*t))", GROUPS),
    ("18: the own decision of a member is ignored", PASS, "Some(_) if dynamic == (false, false) && shape.scalar", "Some(_) if shape.scalar", GROUPS,
     "what is program-lived is dynamic (`mark_program_quiet` marks both), and the opening of a dynamic node that is no "
     "holder raises the barrier past itself (W6), so no holder whose first opening is at or before it is accepted"),
    ("19a: no W7", PASS, "    if classes.is_empty() {\n        return;", "    if !classes.is_empty() {\n        return;", GROUPS),
    ("19b: W7 looks at one instance of a generic class", PASS,
     "own.contains(i).then_some(*number)", "(own.contains(i) && !format!(\"{}\", tcx.display(tcx.deref_ty(t))).contains(\"bool\")).then_some(*number)", GROUPS),
    ("20: W3 without the loop", PASS, "!in_loop[r.region.0 as usize]", "true", GROUPS),
    ("20b: W3 takes the regions to say what repeats", PASS, " && !repeats[r.at.0]", "", GROUPS),
    ("W7: a call in a closure body takes a whole mention twice", PASS, "if !c.is_deref_only() => cancel(&mut pending, c),", "=> cancel(&mut pending, c),",
     unit("a_captured_closure_handed_on_by_its_body_refuses_the_group")),
    ("21: the group is decided before unknown values are promoted", PLAN,
     "together: together::together(bodies, tcx, &st) }",
     "together: {\n        let mut early = State::default();\n        seed_params(bodies, tcx, &mut early);\n        converge(bodies, tcx, &mut early, &mut HashMap::new());\n        together::together(bodies, tcx, &early)\n    } }",
     GROUPS),
    ("22: only the last body analysed keeps its groups", PASS, "        found.push(f);\n", "        found.clear();\n        found.push(f);\n", LINEAR),
    ("23: every holder walks the records again", PASS,
     "let holder = matches!(r.kind, Kind::Holder { .. });\n",
     "let holder = matches!(r.kind, Kind::Holder { .. });\n        if holder {\n            for _ in &f.records {\n                count!(plan_together, 1);\n            }\n        }\n", LINEAR),
    # The three points of the review: work inside one instruction, arena order, the forms of an alias.
    ("A: each capture of an environment is searched for among them all", PASS,
     "// A constant closure is no member.\n", "count!(plan_together, records[maker].children.len());\n                        // A constant closure is no member.\n", LINEAR),
    ("C1: a reborrow hands on a value", PASS,
     "Some(Src::Op(Operand::Copy(p) | Operand::Move(p))) if p.is_bare() => Some(p),", "Some(Src::Op(Operand::Copy(p) | Operand::Move(p) | Operand::Reborrow(p))) if p.is_bare() => Some(p),", EVENTS),
    ("C2: any write of a value makes another name", PASS, "(WriteKind::Assign, _) => {", "(WriteKind::Assign | WriteKind::Move, _) => {", EVENTS,
     "a `Move` statement is accepted by the first walk only: the second takes the mention for a hand-on only under `Assign`, and refuses it"),
    ("C3: a second consumer of one member is allowed", PASS, "member.consumers == 1 &&", "member.consumers >= 1 &&", GROUPS),
]

if __name__ == "__main__":
    mutate.MUTATIONS = MUTATIONS
    mutate.main()
