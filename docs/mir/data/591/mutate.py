#!/usr/bin/env python3
"""#591: each mutation breaks one rule and has to turn the named test red.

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


def codegen(name):
    return ["cargo", "test", "--features", "codegen", "--lib", name], {}, name


def runs(names):
    return ["cargo", "test", "--features", "codegen", "--test", "block_values", "every_fixture"], {"BLOCK_VALUES": names}, "every_fixture_runs_clean_in_all_modes"


UNKNOWN = "what_goes_to_a_place_of_unknown_age_is_not_handed_out"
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
IF = "HirExprKind::If { then_block, else_block, .. } => std::iter::once(then_block).chain(else_block).collect(),"
VERIFY, REFS, STMT, LOWER, REFOPS = "src/mir/verify.rs", "src/mir/build/refs.rs", "src/mir/build/stmt.rs", "src/codegen/llvm/lower.rs", "src/codegen/llvm/ref_ops.rs"
KEEP = "a_kept_handle_goes_to_a_region_around_it_and_changes_nothing_else"
ONLY = "a_handle_is_kept_on_the_way_to_a_region_only"
FROZEN = "the_object_a_result_is_made_for_is_frozen_before_the_call"
ALIKE = "(Some(a), Some(b)) if a == b && !adaptive && !self.tcx.is_adap_ref(a) => None,"
AROUND = "ArenaTarget::Region(r) if self.eff(*r) == Own::Lex(*r) && self.eff(region) != Own::Lex(*r) && self.nested(region, *r))"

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
    ("nothing out of an `if`", LEAVE, IF, "HirExprKind::If { .. } => Vec::new(),", runs("if_field")),
    ("nothing out of a `when`", LEAVE, "HirExprKind::Match { arms, .. } => arms.iter().map(|a| &a.body).collect(),", "HirExprKind::Match { .. } => Vec::new(),", runs("when_field")),
    ("nothing out of `?:`", LEAVE,
     "            self.note_leaf(lhs, &Leaf { into: self.before_choice(&at.into), ..at.clone() });\n            return self.note_leaf(rhs, at);\n", "            return;\n", runs("elvis_left,elvis_right")),
    ("an inner block has the last word", LEAVE,
     "if self.tcx.is_managed_ref(e.ty) && !self.leaves.contains_key(&e.id) {", "if self.tcx.is_managed_ref(e.ty) {", mir(ONCE)),
    ("the handle is made for the place the value goes to", LEAVE, "{ at.into } else { ArenaTarget::Region(at.region) }", "{ at.into } else { self.sink.clone() }", mir(ONCE)),
    ("every object ends with the block", LEAVE, "if self.outlives_block(receiver, &at) {", "if false && self.outlives_block(receiver, &at) {", mir(ONCE)),
    ("no object ends with the block", LEAVE, "if self.outlives_block(receiver, &at) {", "if true || self.outlives_block(receiver, &at) {", mir(ONCE)),
    ("a name of the block counts as one from before it", LEAVE,
     "self.scopes[..at.scopes].iter()", "self.scopes.iter()", mir(ONCE)),
    ("a payload has no origin", OWN,
     "                self.note_payload(b.local, scrutinee, matched_in);\n", "", mir(ONCE)),
    ("what a literal holds is where the literal is", LEAVE,
     "return !held && self.is_around(&sink, at)", "return self.is_around(&sink, at)", mir(ONCE)),
    ("a payload is where its enum is", LEAVE,
     "(local, Origin { held: true, matched_in, ..o })", "(local, o)", mir(ONCE)),
    ("wherever the value goes is around the block", LEAVE,
     "            _ => false,\n        }\n    }\n\n    /// Notes", "            _ => true,\n        }\n    }\n\n    /// Notes", mir(ONCE)),
    ("the handle is made before the side is picked", OWN,
     "            let is_none = self.temp(self.bool_ty);\n", "            let l = self.settle(lhs, l)?;\n            let is_none = self.temp(self.bool_ty);\n", mir("a_side_of_elvis_is_picked_before_its_handle_is_made")),
    # --- PR B: the route of a value ---
    ("nothing out of an `if val`", LEAVE, "HirExprKind::PresenceMatch { some_block, none_block, .. } => std::iter::once(some_block).chain(none_block).collect(),",
     "HirExprKind::PresenceMatch { .. } => Vec::new(),", runs("returned_last_handle,kept_val_of_the_arm")),
    ("a returned block is made for its region", LEAVE, "if self.returned.contains(&e.id) { ArenaTarget::ResultSink } else { self.outer_sink() }", "self.outer_sink()", mir("a_returned_block_is_made_for_the_result_in_the_arm")),
    ("only the outermost expression is returned", LEAVE, "            self.note_returned(v);\n", "            let _ = v;\n", runs("returned_last_handle")),
    ("a returned call is made for the loop", "src/mir/build/expr.rs", "        if self.returned.contains(&id) {\n            return ArenaTarget::ResultSink;\n        }\n", "", runs("returned_last_handle")),
    ("a returned conversion is made for the loop", "src/mir/build/expr.rs", "if self.returned.contains(&e.id) { ArenaTarget::ResultSink } else { self.sink.clone() }", "self.sink.clone()", runs("returned_in_a_loop_as_the_other_kind")),
    ("a conversion is where the returned value begins", LEAVE, "            return self.note_returned(inner);\n", "            let _ = inner;\n", runs("returned_in_a_loop_and_converted")),
    ("a call is handed on for where the value goes", LEAVE, "                Some(given) => given.clone(),", "                Some(_) => at.into,", mir(FROZEN)),
    ("a name from before the block is made anew", LEAVE, "if self.is_before(l, &at) {", "if false {", mir("a_name_from_before_an_if_val_is_handed_on_as_it_is")),
    ("the left side of `?:` is always for the target", LEAVE, "Some(here) if self.younger(sink, here) =>", "Some(here) if false && self.younger(sink, here) =>", runs("left_of_elvis_for_a_younger_target")),
    ("the left side of `?:` is never for the target", LEAVE, "Some(here) if self.younger(sink, here) =>", "Some(here) if true || self.younger(sink, here) =>", runs("left_of_elvis_for_a_younger_target")),
    ("an arena of any region is younger", LEAVE, "self.made_with.get(&Local(*n)) == Some(&here)", "{ let _ = here; self.made_with.contains_key(&Local(*n)) }", mir("a_target_is_younger_only_than_the_region_it_was_made_in")),
    ("an object nobody placed is younger", LEAVE, "self.built_in.get(l).is_some_and(|a| self.younger(a, here))", "self.built_in.get(l).is_none_or(|a| self.younger(a, here))", runs("left_of_elvis_for_a_younger_target")),
    ("a payload is where its enum is, wherever the `when` stands", LEAVE, "if o.matched_in.is_some_and(|r| r != at.region) {", "if o.matched_in.is_some_and(|r| r != at.region) && false {", runs("payload_of_an_older_enum_in_the_block")),
    ("the object is not frozen", LEAVE, "ArenaTarget::ObjectArena(l) if hands_on && ", "ArenaTarget::ObjectArena(l) if false && hands_on && ", mir(FROZEN)),
    # --- PR B: a kept handle ---
    ("no handle is kept", LEAVE, "let keep = !adaptive && matches!(owner, ArenaTarget::Region(_));", "let keep = false;", runs("kept_from_calls,kept_from_holders")),
    ("one for the result is kept", LEAVE, "matches!(owner, ArenaTarget::Region(_));", "matches!(owner, ArenaTarget::Region(_) | ArenaTarget::ResultSink);", mir(ONLY)),
    ("one for an object is kept", LEAVE, "matches!(owner, ArenaTarget::Region(_));", "matches!(owner, ArenaTarget::Region(_) | ArenaTarget::ObjectArena(_));", mir(ONLY)),
    ("a `Ref` is kept", LEAVE, "let keep = !adaptive && matches!", "let keep = matches!", mir(ONLY)),
    ("anything may be named", VERIFY, "        if !matches!(owner, ArenaTarget::Region(_)) {", "        if false && !matches!(owner, ArenaTarget::Region(_)) {", mir(KEEP)),
    ("a kept handle may change its type", VERIFY, ALIKE, ALIKE.replace("a == b && ", ""), mir(KEEP)),
    ("a kept handle may be a `Ref`", VERIFY, ALIKE, "(Some(a), Some(b)) if a == b => None,", mir(KEEP)),
    ("a kept handle may be a copy", VERIFY, "            Operand::Move(p) if self.is_ref_local(p, &[LocalKind::Temp]) => p,\n            _ => return Some(\"a Rehome that", "            Operand::Move(p) | Operand::Copy(p) if self.is_ref_local(p, &[LocalKind::Temp]) => p,\n            _ => return Some(\"a Rehome that", mir(KEEP)),
    ("a region without an arena is an owner", LEASE, AROUND, "ArenaTarget::Region(r) if self.eff(region) != Own::Lex(*r) && self.nested(region, *r))", unit("a_kept_handle_names_a_region_with_an_arena")),
    ("the region of the statement is around it", LEASE, AROUND, "ArenaTarget::Region(r) if self.eff(*r) == Own::Lex(*r) && self.nested(region, *r))", unit("a_kept_handle_names_a_region_with_an_arena")),
    ("a region beside it is around it", LEASE, AROUND, "ArenaTarget::Region(r) if self.eff(*r) == Own::Lex(*r) && self.eff(region) != Own::Lex(*r))", unit("a_kept_handle_names_a_region_with_an_arena")),
    ("a kept handle may be `Weak` for Conf", LEASE, "\"Rehome\", !*adaptive && !*keep, rep", "\"Rehome\", !*adaptive, rep", unit("a_kept_handle_is_judged_as_counted")),
    ("`Weak` is kept, not `Strong`", REFOPS, "const REF_KIND_STRONG: u64 = 3;", "const REF_KIND_STRONG: u64 = 4;", codegen("the_number_of_a_strong_handle_is_that_of_the_runtime")),
    ("every kind is kept", REFOPS, "build_conditional_branch(strong, done, make)", "build_conditional_branch(self.context.bool_type().const_all_ones(), done, make)", runs("if_field,when_field")),
    ("the lease that was kept is released", REFOPS, "        self.builder.build_conditional_branch(strong, done, make)?;", "        self.ref_drop(f, reference)?;\n        self.builder.build_conditional_branch(strong, done, make)?;", runs("kept_from_calls")),
    ("a kept handle holds one lease more", REFOPS, "        let kept = self.builder.get_insert_block().expect(\"positioned in a block\");\n",
     "        let reference = { let more = self.ref_clone(f, reference)?; let _ = more; reference };\n        let kept = self.builder.get_insert_block().expect(\"positioned in a block\");\n", runs("kept_counts")),
    ("codegen forgets the flag", LOWER, "let r = if *keep {", "let r = if false && *keep {", runs("kept_from_calls")),
    # --- #534: a plain block ---
    ("a plain block hands on no call", LEAVE, "|| (r != at.region && self.stays(&target, at))", "", runs("issue_534")),
    ("a call is handed on to a place of any age", LEAVE, "r != at.region && self.stays(&target, at)", "r != at.region", mir(UNKNOWN)),
    ("a plain block hands on no name", LEAVE, "} else if self.ends_before(declared, &at) && self.stays(&self.sink, &at) {", "} else if false {", runs("name_of_the_block")),
    ("a name is handed to a place of any age", LEAVE, " && self.stays(&self.sink, &at) {", " {", mir(UNKNOWN)),
    ("a name is handed on whether an arena ends or not", LEAVE, "between.iter().any(|o| o.pushed)", "between.iter().any(|_| true) || true", mir(ONCE)),
    ("the home of a variable is no place", LEAVE, "&& self.is_around(&ArenaTarget::Region(d.region), at)", "&& false", runs("call_out_of_a_block")),
]

if __name__ == "__main__":
    runner.main()
