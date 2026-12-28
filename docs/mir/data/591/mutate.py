#!/usr/bin/env python3
"""#591, PR A: each mutation breaks one rule and has to turn the named test red.

Run in a clean worktree, as one guarded job: `scripts/guarded.sh python3 docs/mir/data/591/mutate.py [number..]`. The runner, and what it
takes for `caught`, is that of #565."""
import importlib.util
import pathlib

spec = importlib.util.spec_from_file_location("mutate_565", pathlib.Path(__file__).parent.parent / "565/mutate.py")
runner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner)

LEASE, ENDS = "src/mir/lease.rs", "src/mir/lease/ends.rs"
LEAVE, OWN, MOD = "src/mir/build/leave.rs", "src/mir/build/own.rs", "src/mir/build/mod.rs"


def mir(name):
    return ["cargo", "test", "--no-default-features", "--test", "block_values", name], {}, name


def unit(name):
    return ["cargo", "test", "--no-default-features", "--lib", name], {}, name


def runs(names):
    return ["cargo", "test", "--features", "codegen", "--test", "block_values", "every_fixture"], {"BLOCK_VALUES": names}, "every_fixture_runs_clean_in_all_modes"


ONCE = "only_a_handle_that_would_end_with_the_block_is_handed_out_and_only_once"
SLOT = "a_new_observation_in_the_slot_does_not_renew_what_the_old_one_kept"
REACHED = "what_is_reached_from_an_observed_object_depends_on_the_observation_too"
INNER = "an_object_in_a_field_or_a_payload_is_not_the_one_that_holds_it"
NEEDS = "an_operation_that_needs_the_target_is_refused_after_the_observation"
ALONE = "an_operation_on_the_handle_alone_is_accepted_after_the_observation"
DIRECT = "a_variable_is_observed_directly_only_while_its_observation_lasts"
CALL = "a_call_result_does_not_outlive_the_region_of_the_call"
RETURN = "a_returned_handle_does_not_depend_on_the_function"
ELEMENT = "an_element_depends_on_the_observation_its_buffer_was_reached_under"
ARRAY = "an_element_of_an_array_of_the_object_needs_the_object"
CLOSURE = "an_object_from_a_closure_depends_on_what_the_closure_does"
LIVE = "st.live.insert(d, Lease { target, carrier: Self::ends_of(st, d), clone_targets: Tg::new() });"
IF = "for v in std::iter::once(then_block).chain(else_block).filter_map(value_of) {"

runner.MUTATIONS = [
    # --- the verifier ---
    ("a join keeps only what both paths know", ENDS,
     "        if !b.contains_key(l) {\n            ends.extend(unknown_end());\n        }\n    }\n    out\n",
     "        let _ = ends;\n    }\n    out.retain(|l, _| a.contains_key(l) && b.contains_key(l));\n    out\n", unit("a_join_with_a_path_that_knows_nothing_keeps_every_obligation")),
    ("a path without an entry adds nothing", ENDS,
     "out.entry(*l).or_insert_with(unknown_end).extend(ends);", "out.entry(*l).or_default().extend(ends);", unit("a_join_with_a_path_that_knows_nothing_keeps_every_obligation")),
    ("a pin that ended stays a pin", ENDS,
     "        ends.insert(End::Gone(o));", "        ends.insert(End::Pin(o));", unit("a_pin_that_ended_does_not_come_back_with_the_slot")),
    ("a root counts, whoever ends it", LEASE,
     ".map(|last| ends::arenas(last.into_iter().chain([o]))),", ".map(|_| ends::arena(o)),", mir("a_root_counts_until_its_last_owner_ends")),
    ("the instance of the arena is not asked for", LEASE,
     "let kept = |q: &Place| match self.proven_place_owner(st, q)? {", "let kept = |q: &Place| match st.f.get(&q.local).copied()? {", mir("a_new_instance_of_the_arena_does_not_keep_an_object_of_the_one_before")),
    ("what the object was made from is left out", LEASE,
     ".chain(made_from.cloned())", "", mir(REACHED)),
    ("nothing known is no obligation", LEASE,
     "        if c.remove(&End::Arena(Own::AnyScoped)) || unproven {", "        if c.remove(&End::Arena(Own::AnyScoped)) && false {", mir("the_region_of_the_variable_is_what_is_left")),
    ("a copy of an object forgets where it is from", LEASE,
     "            } else if let Some(p) = src_place.filter(|_| self.leads_to_object(dst.local)) {", "            } else if let Some(p) = src_place.filter(|_| false) {", mir("an_object_of_unknown_origin_ends_with_the_block_that_got_it")),
    ("a call result is no argument", LEASE,
     "let from = args.iter().chain(callee)", "let from = args[..0].iter().chain(callee)", mir(REACHED)),
    ("a payload is as good as anything", LEASE,
     ".map(|(d, p)| (*d, self.object_ends(st, p))).collect(),", ".map(|(d, _)| (*d, ends::arena(self.eff(t.region)))).collect(),", mir(REACHED)),
    ("an object a call made is in no arena", LEASE,
     "from.chain([End::Arena(self.eff(t.region))]).collect();", "from.collect();", mir(INNER)),
    ("what is in a field is where its holder is", LEASE,
     "let inner = self.inner_object(p).as_ref().map(kept);", "let inner = self.inner_object(p).filter(|_| false).as_ref().map(kept);", mir(INNER)),
    ("the owner of an object in a field is not looked at", LEASE,
     "let inner = self.inner_object(p).as_ref().map(kept);", "let inner = self.inner_object(p).as_ref().map(|_| None::<Ends>);", mir(INNER)),
    ("an observed object is kept by nothing in particular", LEASE,
     "                g.carrier = Some(BTreeSet::from([End::Pin(*obs)]));\n", "", mir("an_observed_object_is_kept_by_its_observation_and_no_longer")),
    ("a release does not end the observation", LEASE,
     "            StmtKind::ObservationRelease(o) => Self::end_observation(st, *o, \"its release\", rep, si),\n", "", mir("an_observed_object_is_kept_by_its_observation_and_no_longer")),
    ("nor does the end of its region", LEASE,
     "        for o in ending {\n", "        for o in ending.into_iter().filter(|_| false) {\n", mir("an_observed_object_is_kept_by_its_observation_and_no_longer")),
    ("nor a new one in the slot", LEASE,
     "            StmtKind::Observe { obs, .. } => Self::end_observation(st, *obs, \"it: the slot is taken again\", rep, si),\n", "", mir(SLOT)),
    ("a read does not ask whether the observation is over", LEASE,
     "        for o in ends.iter().filter_map(|e| if let End::Gone(o) = e { Some(o) } else { None }) {", "        for o in ends.iter().filter_map(|e| if let End::Gone(o) = e { Some(o) } else { None }).filter(|_| false) {", mir("in_a_loop_the_slot_of_an_observation_is_new_each_time")),
    ("nothing goes on to the target", LEASE, "let looks = looks_at_target(&s.kind);", "let looks = false;", mir(NEEDS)),
    ("`Observe` takes the bits of the handle", LEASE,
     "| StmtKind::RegisterDrop { .. })\n        && ", "| StmtKind::RegisterDrop { .. } | StmtKind::Observe { .. })\n        && ", mir(DIRECT)),
    ("`IsNone` goes on to the target", LEASE, "RefOp::Eq { .. } | RefOp::IsNone { .. }", "RefOp::Eq { .. }", mir(DIRECT)),
    ("`Clone` goes on to the target", LEASE, "RefOp::Clone { .. } | RefOp::MoveOut { .. } |", "RefOp::MoveOut { .. } |", mir(ALONE)),
    ("a slot is there without its object", LEASE, "p.filter(|p| looks || !p.is_bare())", "p.filter(|_| looks)", mir(NEEDS)),
    ("a callee does not go on to the target", LEASE,
     "self.needs_kept(st, u, true, rep, None));", "self.needs_kept(st, u, false, rep, None));", mir(NEEDS)),
    ("a closure depends on nothing it captured", LEASE, "carrier: Some(kept.collect())", "carrier: Some(kept.filter(|_| false).collect())", mir(NEEDS)),
    ("a handle the closure owns depends on the variable", LEASE, "                        if owned {\n                            owner.map", "                        if owned && false {\n                            owner.map", mir(ONCE)),
    ("a slice is a new array", LEASE,
     "gens.extend(base.place().map(|p| Gen {", "gens.extend(base.place().filter(|_| false).map(|p| Gen {", mir(ARRAY)),
    ("only objects lead to one", LEASE,
     "!self.tcx.is_managed_ref(d.ty) && crate::mir::plan::carries(self.tcx, d.ty)", "self.tcx.holds_object(self.tcx.deref_ty(d.ty))", mir(NEEDS)),
    ("an array of handles is a new one", LEASE,
     "crate::mir::plan::carries(self.tcx, d.ty))\n", "crate::mir::plan::carries(self.tcx, d.ty) && !self.tcx.is_array(d.ty))\n", mir(ARRAY)),
    ("what a closure hands back does not depend on it", LEASE, "let from = args.iter().chain(callee)", "let from = args.iter().chain(callee.filter(|_| false))", unit(CLOSURE)),
    ("an element depends on nothing its buffer does", LEASE,
     "            c.extend(self.object_ends(st, p));\n        }\n        let Some(d) = dst", "            let _ = (c, p);\n        }\n        let Some(d) = dst", unit(ELEMENT)),
    ("a view is no way to an element", LEASE,
     "            IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw => carrier = Some(Ends::new()),\n", "", unit(ELEMENT)),
    ("a copy of a buffer is a new one", LEASE, "                g.carrier = Some(self.object_ends(st, sp));\n", "", unit(ELEMENT)),
    ("the lease of a call result depends on nothing", LEASE, LIVE, LIVE.replace("Self::ends_of(st, d)", "Ends::new()"), mir(CALL)),
    ("a temporary after a join depends on what one path knows", LEASE,
     "        e.carrier.extend(x.carrier.iter().copied());\n", "", mir(CALL)),
    ("a returned handle may depend on a region", LEASE,
     ".and_then(|c| self.outlives(&Tg::new(), c, r))", ".and_then(|_| None::<String>)", mir(RETURN)),
    ("a returned handle may depend on an observation", LEASE,
     "            self.needs_kept(st, Use::Read(&Place::local(self.body.ret)), true, rep, None);\n", "", mir(RETURN)),
    # --- the builder ---
    ("nothing out of an `if`", LEAVE, IF, "for v in std::iter::once(then_block).chain(else_block).filter_map(value_of).filter(|_| false) {", runs("if_field")),
    ("nothing out of a `when`", LEAVE,
     "for v in arms.iter().filter_map(|a| value_of(&a.body)) {", "for v in arms.iter().filter_map(|a| value_of(&a.body)).filter(|_| false) {", runs("when_field")),
    ("nothing out of `?:`", LEAVE,
     "                self.note_leaf(lhs, at);\n                self.note_leaf(rhs, at);\n", "                let _ = (lhs, rhs);\n", runs("elvis_left,elvis_right")),
    ("an inner block has the last word", LEAVE,
     "if self.tcx.is_managed_ref(e.ty) && !self.leaves.contains_key(&e.id) {", "if self.tcx.is_managed_ref(e.ty) {", mir(ONCE)),
    ("the handle is made for the place the value goes to", LEAVE,
     "self.materialize(op, e.ty, &ArenaTarget::Region(at.region), span_of(e))", "self.materialize(op, e.ty, &self.sink.clone(), span_of(e))", mir(ONCE)),
    ("every object ends with the block", LEAVE,
     " || self.outlives_block(receiver, at) {", " {", mir(ONCE)),
    ("no object ends with the block", LEAVE,
     " || self.outlives_block(receiver, at) {", " || self.origin(receiver, &self.sink).is_some() {", mir(ONCE)),
    ("a name of the block counts as one from before it", LEAVE,
     "self.scopes[..at.scopes].iter()", "self.scopes.iter()", mir(ONCE)),
    ("a payload has no origin", OWN,
     "                self.note_payload(b.local, scrutinee);\n", "", mir(ONCE)),
    ("what a literal holds is where the literal is", LEAVE,
     "return !held && self.is_around(&sink, at)", "return self.is_around(&sink, at)", mir(ONCE)),
    ("a payload is where its enum is", LEAVE,
     "(local, Origin { held: true, ..o })", "(local, o)", mir(ONCE)),
    ("wherever the value goes is around the block", LEAVE,
     "            _ => false,\n        }\n    }\n\n    /// Notes", "            _ => true,\n        }\n    }\n\n    /// Notes", mir(ONCE)),
    ("the handle is made before the side is picked", OWN,
     "            let is_none = self.temp(self.bool_ty);\n", "            let l = self.settle(lhs, l)?;\n            let is_none = self.temp(self.bool_ty);\n", mir("a_side_of_elvis_is_picked_before_its_handle_is_made")),
]

if __name__ == "__main__":
    runner.main()
