#!/usr/bin/env python3
"""#565: each mutation breaks one rule of the planner and has to turn the named test red.

Run in a clean worktree, as one guarded job: `scripts/guarded.sh python3 docs/mir/data/565/mutate.py [number..]`.
A mutant listed with a reason is equivalent: it changes no verdict, and the reason says why.
A mutant is `caught` only when the test named for it ran and failed. A build that fails, a run that reaches no result, no
test run at all, another test failing, a refusal or a timeout are each reported as what they are and fail the script.
Every command is first run without a mutation: one whose named test does not pass on its own can catch nothing. A command
that does not end (a mutant can loop the planner) is killed with everything it started. `test_mutate.py` tests these rules.
The source file is restored after every mutation."""
import os
import pathlib
import re
import signal
import subprocess
import sys

# Seconds for one command, the incremental build included; the slowest takes about two minutes.
LIMIT = 420

PLAN, CLOSURES = "src/mir/plan.rs", "src/mir/plan/closures.rs"
BUILD, LOWER, VERIFY = "src/mir/build/expr.rs", "src/codegen/llvm/lower.rs", "src/mir/verify.rs"
CARGO = ["cargo", "test", "--features", "codegen"]


def matrix():
    return CARGO + ["--test", "closure_writes", "the_plan"], {}, "the_plan_places_each_object_of_the_matrix_as_it_says"


def runs(*names):
    return CARGO + ["--test", "closure_writes", "every_fixture"], {"CLOSURE_WRITES": ",".join(names)}, "every_fixture_runs_clean_in_all_modes"


def unit(name):
    return CARGO + ["--lib", name], {}, name


def environment(name):
    return CARGO + ["--test", "closure_captures", name], {}, name


MUTATIONS = [
    ("a store into a captured variable adds no origin", PLAN,
     "            self.st.mark_dynamic(&targets);\n            self.add(slot.local, &targets);\n            return;",
     "            self.st.mark_dynamic(&targets);\n            return;", matrix()),
    ("a bare store into a captured variable makes an edge", PLAN,
     "        if slot.is_bare() && self.st.caps.param(self.id, slot.local).is_some() {", "        if false {", matrix()),
    ("a call destination is not unfollowed", PLAN,
     "                        unfollowed.extend(defs.iter().copied());\n                        seeds.extend(defs);\n                    }\n                }\n            }",
     "                        seeds.extend(defs);\n                    }\n                }\n            }", unit("a_call_writing_the_captured_variable")),
    ("a capture by address says no Rebind", PLAN,
     "if mode == crate::hir::CaptureMode::ByAddress && !sources.is_empty() {", "if false && !sources.is_empty() {", runs("later_copy", "block")),
    ("InPlace writes go to the creator's variable", PLAN,
     "Some((_, crate::hir::CaptureMode::InPlace)) => Owner::Env,", "Some((v, crate::hir::CaptureMode::InPlace)) => Owner::Var(v),", matrix(),
     "the operand of an InPlace capture is a copy made at the literal, never the creator's variable; what the body writes into it comes from captures (held by the environment's arena already), own allocations or calls, program-lived either way"),
    ("a lease of a written variable takes the body's region", PLAN,
     "Some((v, crate::hir::CaptureMode::ByAddress)) => Owner::Var(v),", "Some((_, crate::hir::CaptureMode::ByAddress)) => Owner::Region(self.body.locals[l.0 as usize].region),", runs("own_alloc", "own_alloc_val")),
    ("contents reach only objects and fields", CLOSURES,
     "Some(o) if st.deep.contains(&n) => st.reach_all(o),", "Some(o) if st.deep.contains(&n) => st.reach(o),", matrix()),
    ("an argument of a closure call keeps what it holds", CLOSURES,
     "            let refs = self.closure_value_refs(a);\n            self.st.escape_refs(&refs);", "            let refs = self.closure_value_refs(a);", matrix()),
    ("a parameter of a call brings nothing", CLOSURES,
     "                    None => Origins::from([OUTSIDE]),", "                    None => Origins::new(),", unit("marked_unknown")),
    ("a closure call result is only what it holds", CLOSURES,
     "            value.insert(OUTSIDE);\n            self.add(dest.local, &value);", "            self.add(dest.local, &value);", unit("marked_unknown")),
    ("a write is not handed on through a closure", CLOSURES,
     ".filter(|&&(id, l, function, j, mode)| mode == CaptureMode::ByAddress &&", ".filter(|&&(id, l, function, j, mode)| false && mode == CaptureMode::ByAddress &&", runs("nested_then_copy")),
    ("a Ref handed to a named call escapes the closure", PLAN,
     "pass.st.mark_program_quiet(&v);", "pass.st.mark_program(&v);", matrix()),
    ("a returned reference escapes the closure", PLAN,
     "            if self.tcx.is_managed_ref(decl.ty) {\n                self.st.mark_program_quiet(value);", "            if self.tcx.is_managed_ref(decl.ty) {\n                self.st.mark_program(value);", matrix()),
    ("escapes are not part of the size", PLAN, "            + self.escapes.len()\n", "", unit("every_new_monotone_set")),
    ("open variables are not part of the size", PLAN, "            + self.open.len()\n", "", unit("every_new_monotone_set")),
    ("refs_escape is not part of the size", PLAN, "            + self.refs_escape.len()\n", "", unit("every_new_monotone_set")),
    ("a write through OUTSIDE vanishes", PLAN,
     "        if owner != OUTSIDE {\n            return self.obj.hold(owner, held);\n        }\n",
     "        if owner != OUTSIDE {\n            return self.obj.hold(owner, held);\n        }\n        if owner == OUTSIDE {\n            return;\n        }\n", unit("a_write_through_outside")),
    ("OUTSIDE keys a fact", PLAN, "        if owner != OUTSIDE {\n            return self.obj.hold(owner, held);", "        if true {\n            return self.obj.hold(owner, held);", unit("a_write_through_outside")),
    ("OUTSIDE is proof", PLAN, "!owners.is_empty() && !owners.contains(&OUTSIDE)", "!owners.is_empty()", unit("a_set_with_outside")),
    ("OUTSIDE is lost on return", PLAN,
     "            if *n == OUTSIDE {\n                put(vec![*b], Fact::Returned(*n));", "            if false {\n                put(vec![*b], Fact::Returned(*n));", unit("returns_from_outside")),
    ("rewritten is only the writes that add origins", CLOSURES,
     "                    Use::Def(p) if replaces(body, tcx, p) => p.local,", "                    Use::Def(p) if replaces(body, tcx, p) && false => p.local,", unit("a_write_of_nothing")),
    ("a write by a terminator is not seen", CLOSURES,
     "                if let Some(t) = &block.term {\n                    t.kind.walk(&mut write);\n                }\n", "", unit("a_call_writing_the_captured_variable")),
    ("an owner not yet known promotes", CLOSURES,
     "                            if holders.is_empty() {\n                                continue;\n                            }\n", "", matrix()),
    ("the environment keeps nothing", CLOSURES,
     "                            if dst.is_bare() {\n                                self.add(dst.local, &targets);\n                            }\n", "", runs("env_two", "env_passed", "inplace_ref"),
     "what a body can write into its environment is already in the environment's origins: its captures, or OUTSIDE"),
    ("closures in fields are not replayed", CLOSURES,
     "                Fact::FieldCaps(a, i, bs) => {\n                    let t = union(self.st, bs);\n                    for x in map(self.st, *a) {\n                        self.st.hold(x, Held::Caps(*i, &t));\n                    }\n                }",
     "                Fact::FieldCaps(..) => {}", matrix()),
    ("the index is built in the first round only", PLAN,
     "        st.index = Index::of(st);", "        if sites.is_empty() {\n            st.index = Index::of(st);\n        }", matrix()),
    ("a store through OUTSIDE promotes nothing", PLAN,
     "            if unnamed {\n                st.hold(OUTSIDE, Held::Caps(i, c));\n            }\n", "", unit("a_closure_stored_through_an_owner_nobody_can_name")),
    ("a named owner beside OUTSIDE loses the fact", PLAN,
     "            if !owners.is_empty() && complete {\n                for &o in", "            if proves(&owners) && complete {\n                for &o in", unit("a_known_owner_beside_outside")),
    ("a read beside OUTSIDE drops what the named owners hold", PLAN,
     "        if owners.is_empty() || !complete {\n            return cur", "        if !proves(&owners) || !complete {\n            return cur", unit("a_closure_read_through_a_known_owner")),
    ("a result holding something from OUTSIDE is Fresh", PLAN,
     "        if !outside && !(seeds", "        if !(seeds", unit("not_fresh")),
    ("nothing is open", PLAN, "        st.open.insert((id, l));", "        let _ = l;", runs("owner_from_payload", "mixed_known_unknown", "id_call")),
    # PR B: where the environment of a written closure lives (builder, lowering, verifier).
    ("a written environment stays in the closure's own region", BUILD,
     "            ArenaTarget::Home(h) if self.holds_captured(*h) => ArenaTarget::Home(*h),\n", "", runs("x565_env_i32_churn", "callable")),
    ("a written environment takes another variable's home", BUILD,
     "if self.holds_captured(*h) => ArenaTarget::Home(*h),", "if self.holds_captured(*h) => ArenaTarget::Home(Local(1)),", runs("two_homes")),
    ("a captured callable has no home of its own", "src/ty/query.rs",
     "|| self.is_text(id) || self.is_callable(id) ||", "|| self.is_text(id) ||", runs("callable", "two_homes")),
    ("a callable bound some other way has no home", LOWER,
     "            homes.entry(Local(i as u32)).or_insert(l.region);\n", "", runs("callable", "cb_nested"),
     "every captured variable is bound by an assignment or is a parameter: the front end refuses to call a callable a `when` arm binds"),
    ("any local may be named as a home", VERIFY,
     "                    if !captured.contains(l) {", "                    if false {", environment("the_home_of_a_variable_that_is_not_captured")),
    ("a literal put into a captured variable is not judged at the store", VERIFY,
     "let wrong = !moved_over && captured.contains(&dst.local)", "let wrong = false && captured.contains(&dst.local)", environment("a_literal_assigned_straight_to_a_captured_variable")),
    ("what a captured variable is left with is not judged", VERIFY,
     "if st.made.get(&x).is_some_and(", "if false && st.made.get(&x).is_some_and(", environment("an_environment_moved_into_a_variable_that_outlives_its_home")),
    ("a field of an object in the home takes any environment", VERIFY,
     "return owners.iter().copied().find(|&x| ", "return owners.iter().copied().find(|&x| false && ", environment("a_literal_stored_straight_into_a_field")),
    ("a closure without captures needs a home too", VERIFY,
     "            StmtKind::Assign(dst, Rvalue::Closure { captures, arena, modes, .. }) if !captures.is_empty() => {", "            StmtKind::Assign(dst, Rvalue::Closure { captures: _, arena, modes, .. }) => {", environment("a_literal_stored_straight_into_a_field")),
    ("the literal and the body disagree on which captures carry a home", LOWER,
     "                        if cx.tcx.is_homed(ty) {", "                        if cx.tcx.is_homed(ty) && !cx.tcx.is_callable(ty) {", runs("callable", "mixed_homes")),
    ("a literal is not followed through copies", VERIFY,
     "                moved_over = captured.contains(&src.local);\n                (dst, self.made.get(&src.local).cloned().unwrap_or_default(), ", "                moved_over = captured.contains(&src.local);\n                (dst, Vec::new(), ", environment("an_environment_handed_on_through_temporaries")),
    ("a copied object loses its home", VERIFY,
     "self.homes.get(&src.local).cloned())", "None)", environment("a_moved_or_copied_object_keeps_its_home")),
    ("where paths meet, the first one's homes are kept", VERIFY,
     "                grew |= into.insert(*x);\n", "                if into.is_empty() {\n                    grew |= into.insert(*x);\n                }\n", environment("an_object_with_two_possible_homes")),
    ("a block already reached is not walked again", VERIFY,
     "if old.join(&st) {", "if old.join(&st) && false {", environment("a_home_that_comes_round_a_loop")),
    ("the fast path skips the rule for a body that captures nothing", VERIFY,
     "        let mut literals = false;\n", "        if captured.is_empty() {\n            return;\n        }\n        let mut literals = false;\n", environment("the_home_of_a_variable_that_is_not_captured")),
    ("a later value does not replace the earlier one", VERIFY,
     "            self.made.remove(&dst.local);\n", "", runs("overwritten_then_moved", "moved_then_overwritten")),
    ("the arena of the object itself is refused for its field", VERIFY,
     "*a != own && ", "", runs("refill_then_field")),
    ("the arena of an object outlives the object's name", VERIFY,
     "                *arena = &ArenaTarget::Current;\n", "", environment("the_objects_own_arena_is_that_of_the_object")),
    ("a home reads as outliving every region to the front end", "src/mir/escape.rs",
     "                ArenaTarget::Home(h) => {\n                    out.insert((depth_of(stack, self.cx.body.locals[h.0 as usize].region), in_loop));\n                }\n", "                ArenaTarget::Home(_) => {}\n", environment("an_environment_moved_into_an_object_is_still_refused")),
    ("a borrowed object loses its home", VERIFY,
     " | StmtKind::Borrow { dst, src, .. }\n", "\n", environment("a_borrowed_object_keeps_its_home")),
]


def run_limited(cmd, env):
    """(returncode or None on timeout, output). The test binary is cargo's child, so the whole group is killed."""
    p = subprocess.Popen(cmd, env={**os.environ, **env}, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, start_new_session=True)
    try:
        out, _ = p.communicate(timeout=LIMIT)
        return p.returncode, out
    except BaseException as e:
        os.killpg(p.pid, signal.SIGKILL)
        out, _ = p.communicate()
        if isinstance(e, subprocess.TimeoutExpired):
            return None, out
        raise


def verdict(code, log, expected):
    """What one run says. `code` is None on a timeout; `expected` names the test that has to decide."""
    if code is None:
        return "TIMEOUT"
    if "guarded: BLOCKED" in log:
        return "BLOCKED"
    if "could not compile" in log:
        return "DID NOT COMPILE"
    results = re.findall(r"^test result: \w+\. (\d+) passed; (\d+) failed", log, re.M)
    if not results:
        return "NO RESULT"
    if sum(int(p) + int(f) for p, f in results) == 0:
        return "NOT RUN"
    outcomes = {o for name, o in re.findall(r"^test (\S+)(?: - should panic)? \.\.\. (ok|FAILED)$", log, re.M) if expected in name}
    if "FAILED" in outcomes:
        return "caught" if code != 0 else "INCONSISTENT"
    if outcomes == {"ok"}:
        # The named test passed: whatever else went wrong is not this rule's test.
        return "SURVIVED" if code == 0 else "OTHER FAILURE"
    return "NOT RUN"


def main():
    # So that a stopped run restores the file it mutated.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    only = sys.argv[1:]
    out = []
    baseline = {}
    for i, (name, path, old, new, (cmd, env, expected), *equivalent) in enumerate(MUTATIONS):
        if only and str(i) not in only:
            continue
        source = pathlib.Path(path)
        text = source.read_text()
        if text.count(old) != 1:
            out.append(f"{i}\tBAD PATTERN ({text.count(old)})\t{name}")
            print(out[-1], flush=True)
            continue
        key = (tuple(cmd), tuple(env.items()), expected)
        if key not in baseline:
            code, log = run_limited(cmd, env)
            baseline[key] = verdict(code, log, expected) == "SURVIVED"
        if not baseline[key]:
            out.append(f"{i}\tBASELINE RED\t{name}\t{' '.join(cmd[4:])}")
            print(out[-1], flush=True)
            continue
        source.write_text(text.replace(old, new))
        try:
            code, log = run_limited(cmd, env)
        finally:
            source.write_text(text)
        said = verdict(code, log, expected)
        if said == "SURVIVED" and equivalent:
            said = "equivalent"
        out.append(f"{i}\t{said}\t{name}\t{' '.join(cmd[4:])} {env.get('CLOSURE_WRITES', '')}".rstrip())
        if equivalent:
            out[-1] += f"\n\t{equivalent[0]}"
        print(out[-1], flush=True)
    counts = {}
    for line in out:
        said = line.split("\t")[1]
        counts[said] = counts.get(said, 0) + 1
    print(f"{len(out)} mutations: {counts}")
    if not out or set(counts) - {"caught", "equivalent"}:
        sys.exit(1)


if __name__ == "__main__":
    main()
