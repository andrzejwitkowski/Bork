//! #434 (ADP-M6a.2): what `verify_executable` (structure, Conf, T1, SP) accepts and rejects, at source level. The codegen
//! gate runs exactly this function, so a program rejected here never reaches LLVM.

mod common;

use common::gate_fixtures;
use bork::frontend::check_allowing_unsafe;
use bork::mir::build::build_program;
use bork::mir::safepoint::verify_executable_with;
use bork::mir::Summaries;
use bork::mono::monomorphize;

/// Every finding of `verify_executable` over all bodies of `source`, as `fn name: message`.
fn findings(source: &str) -> Vec<String> {
    findings_with(source, |_| {})
}

/// As `findings`, after `edit` changed the builder's bodies (the planner never produces some shapes, so the verifier's own
/// line of defence is exercised on MIR edited into them).
fn findings_with(source: &str, edit: impl Fn(&mut bork::mir::Body)) -> Vec<String> {
    let (tcx, bodies) = bodies_with(source, edit);
    let sums = Summaries::of(&bodies, &tcx);
    bodies.iter().flat_map(|b| verify_executable_with(b, &tcx, &sums).into_iter().map(move |e| format!("fn {}: {e}", b.name))).collect()
}

/// The builder's bodies for `source` after `edit`, with the type context they were built in.
fn bodies_with(source: &str, edit: impl Fn(&mut bork::mir::Body)) -> (bork::ty::TyCtx, Vec<bork::mir::Body>) {
    let mut result = check_allowing_unsafe(source);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).expect("monomorphizes");
    let mut bodies = build_program(&mono, &result.tcx).expect("builds");
    bodies.iter_mut().for_each(&edit);
    (result.tcx, bodies)
}

/// Every block of `body` that ends in a call of `callee`, found from the terminator, not from a block number.
fn call_blocks(body: &bork::mir::Body, callee: &str) -> Vec<bork::mir::body::BlockId> {
    body.blocks
        .iter()
        .enumerate()
        .filter_map(|(i, b)| match &b.term.as_ref()?.kind {
            bork::mir::TermKind::Call { callee: name, .. } if name == callee => Some(bork::mir::body::BlockId(i as u32)),
            _ => None,
        })
        .collect()
}

/// Asserts that `main` of `source`, after `edit`, has a finding on a block that calls `callee` and mentions `needle`.
fn assert_rejected_at_call(source: &str, edit: impl Fn(&mut bork::mir::Body), callee: &str, needle: &str) {
    let (tcx, bodies) = bodies_with(source, edit);
    let sums = Summaries::of(&bodies, &tcx);
    let main = bodies.iter().find(|b| b.name == "main").expect("main built");
    let calls = call_blocks(main, callee);
    assert!(!calls.is_empty(), "main calls {callee}");
    let errors = verify_executable_with(main, &tcx, &sums);
    assert!(errors.iter().any(|e| e.block.is_some_and(|b| calls.contains(&b)) && e.message.contains(needle)), "{errors:?}");
}

fn assert_clean(source: &str) {
    assert_eq!(findings(source), Vec::<String>::new());
}

fn assert_rejected(source: &str, needle: &str) {
    let f = findings(source);
    assert!(f.iter().any(|m| m.contains(needle)), "expected a finding containing {needle:?}, got {f:#?}");
}

const NESTED: &str = gate_fixtures::NESTED;

#[test]
fn a_class_field_read_through_an_observed_ref_keeps_the_owner_it_was_stored_with() {
    assert_clean(NESTED);
}

const TWO_PARENTS: &str = "class Node { value: i32 }\nclass Child { next: ArenaRef<Node> }\nclass Parent { child: Child }\n\
fun main(): i32 {\n    val outer = Child()\n    var total = 0\n    if (true) {\n        var node = Node(42)\n        val p1: ArenaRef<Parent> = Parent(Child())\n        val p2: ArenaRef<Parent> = Parent(outer)\n        if val (a = p1, b = p2) {\n            a.child.next = node\n            b.child.next = node\n        }\n        total = node.value\n    }\n    return total\n}\n";

/// The planner moves `node` out of the inner region because `p2`'s child lives outside it, so the verifier never sees that
/// shape from the builder. Edit the plan back: `node`'s arena becomes scoped in the inner region, as if the planner had not.
fn scope_node(b: &mut bork::mir::Body) {
    for s in b.blocks.iter_mut().flat_map(|k| k.stmts.iter_mut()) {
        if let bork::mir::StmtKind::ArenaCreateDynamic { parent, scoped, .. } = &mut s.kind {
            if matches!(parent, bork::mir::ArenaTarget::Root) {
                (*parent, *scoped) = (bork::mir::ArenaTarget::Current, true);
            }
        }
    }
}

/// Puts the second `Parent` into the arena of the first, so both objects share one arena.
fn same_arena(b: &mut bork::mir::Body) {
    let mut first = None;
    for s in b.blocks.iter_mut().flat_map(|k| k.stmts.iter_mut()) {
        if let bork::mir::StmtKind::Alloc { kind: bork::mir::AllocKind::Object { class }, arena, .. } = &mut s.kind {
            if class == "Parent" {
                match &first {
                    None => first = Some(arena.clone()),
                    Some(a) => *arena = a.clone(),
                }
            }
        }
    }
}

fn both(b: &mut bork::mir::Body) {
    scope_node(b);
    same_arena(b);
}

/// The statement indexes (`bbN[i]`) of the findings.
fn at(f: &[String]) -> Vec<String> {
    f.iter().map(|m| m.split(": ").nth(1).unwrap().to_string()).collect()
}

#[test]
fn two_parents_in_different_arenas_do_not_share_a_field_owner() {
    // `p1`'s child lives in a scoped arena of the inner region, `p2`'s in the outer region: outside `Scope` of `node`'s
    // arena. The owner proved for `p1.child` must not be read for `p2.child`.
    let f = findings_with(TWO_PARENTS, scope_node);
    assert_eq!(at(&f), ["bb7[5]", "bb7[6]"], "{f:#?}");
    assert!(f.iter().all(|m| m.contains("Conf")), "{f:#?}");
}

#[test]
fn two_parents_in_one_arena_do_not_share_a_field_owner() {
    // Same shape with both `Parent` objects allocated in one arena: an arena is not an object identity.
    let f = findings_with(TWO_PARENTS, both);
    assert_eq!(at(&f), ["bb7[5]", "bb7[6]"], "{f:#?}");
}

#[test]
fn the_fact_belongs_to_the_object_whichever_is_used_first() {
    let reversed = TWO_PARENTS.replace("a.child.next = node\n            b.child.next = node", "b.child.next = node\n            a.child.next = node");
    let f = findings_with(&reversed, scope_node);
    assert_eq!(at(&f), ["bb7[2]", "bb7[3]"], "{f:#?}");
}

#[test]
fn a_call_that_writes_no_class_field_keeps_every_field_owner_fact() {
    // #440 case 1 (was `a_call_drops_every_field_owner_fact`): the empty `touch` proves no class-field write.
    assert!(gate_fixtures::body_names(&gate_fixtures::case1_pure_call()).iter().any(|n| n == "touch"), "helper body must be reachable/verified");
    assert_clean(&gate_fixtures::case1_pure_call());
}

#[test]
fn a_call_that_writes_a_field_of_an_object_reachable_from_its_argument_drops_every_field_owner_fact() {
    // #489: precise per-field `FieldEffects` — `touch` writes `Parent.n` (`i32`), not `Parent.child`, so the `Conf` proof for `Parent.child` holds.
    let callee = gate_fixtures::case1_argument_write_callee_only();
    assert!(gate_fixtures::body_names(&callee).iter().any(|n| n == "touch"), "helper body reachable");
    assert_clean(&callee);
    assert_clean(&gate_fixtures::case1_argument_write());
}

#[test]
fn a_call_that_replaces_the_class_valued_field_used_by_the_conf_proof_drops_the_field_owner_fact() {
    // Actual field-owner invalidation: the callee overwrites the class-valued `child` field used by the caller's Conf proof.
    let callee = gate_fixtures::case1_argument_write_child_callee_only();
    assert!(gate_fixtures::body_names(&callee).iter().any(|n| n == "touch"), "helper body reachable");
    assert_clean(&callee);
    assert_rejected(&gate_fixtures::case1_argument_write_child(), "Conf: Create");
}

#[test]
fn a_call_that_writes_a_field_of_a_fresh_object_drops_every_field_owner_fact() {
    // #489: precise per-field `FieldEffects` — `touch` writes only a field of a fresh `Box`, not `Parent.child`.
    let callee = gate_fixtures::case1_fresh_write_callee_only();
    assert!(gate_fixtures::body_names(&callee).iter().any(|n| n == "touch"), "helper body reachable");
    assert_clean(&callee);
    assert_clean(&gate_fixtures::case1_fresh_write());
}

#[test]
fn a_call_through_a_wrapper_that_writes_a_field_drops_every_field_owner_fact() {
    // #489: `relay` calling `touch(Parent.n)` preserves `Parent.child`; `relay` calling `touch(Parent.child)` drops it and fails `Conf: Create`.
    assert_clean(&gate_fixtures::case1_argument_write_callee_only());
    let unrelated = gate_fixtures::case1_wrapper_argument_write();
    assert!(gate_fixtures::body_names(&unrelated).iter().any(|n| n == "relay"), "wrapper body reachable");
    assert_clean(&unrelated);
    let child = gate_fixtures::case1_wrapper_argument_write_child();
    assert!(gate_fixtures::body_names(&child).iter().any(|n| n == "relay"), "wrapper body reachable");
    assert_rejected(&child, "Conf: Create");
}

#[test]
fn a_site_allocated_in_a_loop_keeps_the_object_identity_of_this_iteration() {
    // #440 case 2 (was `a_site_that_allocates_more_than_once_has_no_object_identity`).
    assert_clean(&gate_fixtures::case2_loop_site());
}

#[test]
fn a_field_overwritten_through_an_alias_is_read_back_with_its_new_owner() {
    // `b.child = Child()` replaces the object `a` reads: the fact is updated for the object, not kept stale.
    let src = "class Node { value: i32 }\nclass Child { next: ArenaRef<Node> }\nclass Parent { child: Child }\n\
fun main(): i32 {\n    var node = Node(42)\n    val parent: ArenaRef<Parent> = Parent(Child())\n    if val (a = parent, b = parent) {\n        b.child = Child()\n        a.child.next = node\n    }\n    return node.value\n}\n";
    assert_clean(src);
}

const BUF_HEAD: &str = "class H {\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }\n}\n\
class S {\n    buf: Buf<i32>\n    n: i32\n}\n";

#[test]
fn a_buffer_a_callee_allocated_in_its_receivers_arena_may_be_stored_next_to_that_receiver() {
    let src = format!("{BUF_HEAD}fun main(): i32 {{\n    unsafe {{\n        val h = H(0)\n        val s = S(h.fresh(2), 0)\n        return s.n\n    }}\n}}\n");
    assert_clean(&src);
}

fn buf_program(extra_methods: &str, extra_funs: &str, body: &str) -> String {
    format!(
        "class H {{\n    n: i32\n    held: Buf<i32>\n    unsafe fun fresh(cap: i32): Buf<i32> {{\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }}\n{extra_methods}}}\n\
class S {{\n    buf: Buf<i32>\n    n: i32\n}}\n{extra_funs}fun main(): i32 {{\n    unsafe {{\n{body}\n        return 0\n    }}\n}}\n"
    )
}

const NO_OWNER: &str = "without a proof that its owner is that object's arena";
const NOT_NEW: &str = "is not proven to be a new allocation that no other field holds";
const H0: &str = "        val h = H(0, bufEmpty::<i32>())\n";

#[test]
fn a_returned_field_is_not_a_fresh_buffer() {
    let get = "    unsafe fun get(): Buf<i32> {\n        return this.held\n    }\n";
    assert_rejected(&buf_program(get, "", &format!("{H0}        val s = S(h.get(), 0)")), NO_OWNER);
}

#[test]
fn a_returned_buffer_that_a_grow_relocated_is_not_a_fresh_buffer() {
    let mk = "    unsafe fun mk(cap: i32): Buf<i32> {\n        val b = bufAlloc::<i32>(arenaOf(this), cap)\n        val c = bufGrow(&b, cap + 4)\n        return b\n    }\n";
    let f = findings(&buf_program(mk, "", &format!("{H0}        val s = S(h.mk(2), 0)")));
    assert!(f.iter().any(|m| m.starts_with("fn main") && m.contains(NO_OWNER)), "the caller gets no owner: {f:#?}");
    assert!(f.iter().any(|m| m.starts_with("fn H.mk") && m.contains("may have been relocated")), "{f:#?}");
}

#[test]
fn a_summary_through_a_wrapper_is_transitive() {
    // #440 case 3 (was `a_summary_is_not_transitive`): `wrap` returns the buffer `H.fresh` allocated in `h`'s arena.
    assert_clean(&gate_fixtures::case3_wrapper());
}

#[test]
fn mutually_recursive_callees_have_no_summary() {
    assert_rejected(&gate_fixtures::case3_mutual_recursion(), NO_OWNER);
}

#[test]
fn a_multi_return_body_with_one_unproven_return_has_no_summary() {
    // Acyclic: one return proven (own fresh allocation), the other an unknown owner.
    assert_rejected(&gate_fixtures::case3_mixed_returns(), NO_OWNER);
}

#[test]
fn a_multi_return_body_with_different_parameter_owners_has_no_summary() {
    // Acyclic: both returns proven but owned by different parameter arenas (a vs b).
    assert_rejected(&gate_fixtures::case3_conflicting_owners(), NO_OWNER);
}

/// Recursion is unknown by policy (#440 case 3). The receiver `Z` holds no buffer, so `buf_leaves` does not already refuse a
/// summary (an `H` receiver would leak its `held` buffer into the recursive call): only the SCC guard in `Summaries::of`
/// stands between these bodies, whose recursive call result is discarded, and a summary that would make `S(z.f(2), 0)` clean.
const Z: &str = "class Z {\n    n: i32\n    unsafe fun direct(cap: i32): Buf<i32> {\n        if (cap > 0) { this.direct(cap - 1) }\n        return bufAlloc::<i32>(arenaOf(this), 1)\n    }\n    unsafe fun even(cap: i32): Buf<i32> {\n        if (cap > 0) { this.odd(cap - 1) }\n        return bufAlloc::<i32>(arenaOf(this), 1)\n    }\n    unsafe fun odd(cap: i32): Buf<i32> {\n        if (cap > 0) { this.even(cap - 1) }\n        return bufAlloc::<i32>(arenaOf(this), 1)\n    }\n    unsafe fun plain(cap: i32): Buf<i32> {\n        return bufAlloc::<i32>(arenaOf(this), 1)\n    }\n}\n";

fn z_program(call: &str) -> String {
    buf_program("", Z, &format!("        val z = Z(0)\n        val s = S({call}, 0)"))
}

#[test]
fn a_recursive_body_gets_no_summary_even_when_its_recursive_call_result_is_discarded() {
    assert_clean(&z_program("z.plain(2)")); // control: the same shape without recursion is summarised
    for call in ["z.direct(2)", "z.even(2)", "z.odd(2)"] {
        assert_rejected(&z_program(call), NO_OWNER);
    }
}

#[test]
fn a_recursive_callee_has_no_summary() {
    let rec = "    unsafe fun again(cap: i32): Buf<i32> {\n        if (cap > 0) { return this.again(cap - 1) }\n        return bufAlloc::<i32>(arenaOf(this), 1)\n    }\n";
    assert_rejected(&buf_program(rec, "", &format!("{H0}        val s = S(h.again(2), 0)")), NO_OWNER);
}

#[test]
fn one_result_stored_into_two_objects_is_a_second_publication() {
    let f = findings(&buf_program("", "", &format!("{H0}        val b = h.fresh(2)\n        val s = S(b, 0)\n        val t = S(b, 0)")));
    assert!(f.iter().any(|m| m.contains(NOT_NEW)), "{f:#?}");
}

#[test]
fn every_call_is_a_new_allocation() {
    assert_clean(&buf_program("", "", &format!("{H0}        val s = S(h.fresh(2), 0)\n        val t = S(h.fresh(3), 0)")));
}

#[test]
fn two_call_results_alive_at_once_are_two_allocations() {
    // #440 Task 7 (H-439-8 killer): the second call must not make the first, still unpublished, result an earlier instance.
    assert_clean(&buf_program("", "", &format!("{H0}        val a = h.fresh(2)\n        val b = h.fresh(3)\n        val s = S(a, 0)\n        val t = S(b, 0)")));
}

#[test]
fn a_buffer_owned_by_another_arena_than_the_object_that_holds_it_is_rejected() {
    // `h` lives in the outer region, `s` in the inner one: the buffer is `h`'s arena's, not `s`'s.
    let body = format!("{H0}        if (true) {{\n            val s = S(h.fresh(2), 0)\n        }}");
    let f = findings(&buf_program("", "", &body));
    assert!(f.iter().any(|m| m.contains(NO_OWNER)), "{f:#?}");
}

#[test]
fn a_buffer_handed_to_another_function_before_it_is_returned_has_no_summary() {
    let mk = "    unsafe fun mk(cap: i32): Buf<i32> {\n        val b = bufAlloc::<i32>(arenaOf(this), cap)\n        keep(b)\n        return b\n    }\n";
    let keep = "unsafe fun keep(b: Buf<i32>) {\n}\n";
    assert_rejected(&buf_program(mk, keep, &format!("{H0}        val s = S(h.mk(2), 0)")), NO_OWNER);
}

#[test]
fn a_call_in_a_loop_allocates_a_new_buffer_every_iteration() {
    let body = format!("{H0}        val s = S(bufEmpty::<i32>(), 0)\n        var i = 0\n        while (i < 3) {{\n            s.buf = h.fresh(2)\n            i = i + 1\n        }}");
    assert_clean(&buf_program("", "", &body));
}

fn unsafe_method(methods: &str) -> String {
    format!("class H {{\n    n: i32\n    a: Buf<i32>\n    b: Buf<i32>\n{methods}}}\nfun main(): i32 {{\n    unsafe {{\n        val h = H(0, bufEmpty::<i32>(), bufEmpty::<i32>())\n        return h.run()\n    }}\n}}\n")
}

#[test]
fn an_alias_of_a_field_from_a_call_without_a_summary_dies_when_the_field_grows() {
    // `get` hands the buffer to `keep` before returning it, so it has no `BufResult`: `old` has no `names` entry, yet it may be
    // `this.a`, which `grow` relocates.
    let get = "    unsafe fun get(): Buf<i32> {\n        val b = this.a\n        this.keep(b)\n        return b\n    }\n    unsafe fun keep(b: Buf<i32>) {\n    }\n\
    unsafe fun grow() {\n        val o = this.a\n        this.a = bufGrow(&o, 8)\n    }\n";
    let run = |use_old: &str| unsafe_method(&format!("{get}    unsafe fun run(): i32 {{\n        val old = this.get()\n        this.grow()\n        return {use_old}\n    }}\n"));
    assert_clean(&run("this.a.cap()"));
    assert_rejected(&run("old.cap()"), RELOCATED_USE);
}

#[test]
fn a_rebound_callee_that_returns_the_new_field_buffer_gives_a_live_result() {
    // `growAndGet` relocates `this.a`, stores the new buffer and returns it: `FieldGrowth::Rebound`, and the result is no old alias.
    let grow = "    unsafe fun growAndGet(): Buf<i32> {\n        val old = this.a\n        this.a = bufGrow(&old, 8)\n        this.keep(this.a)\n        return this.a\n    }\n    unsafe fun keep(b: Buf<i32>) {\n    }\n";
    let run = |body: &str| unsafe_method(&format!("{grow}    unsafe fun wrap(): Buf<i32> {{\n        return this.growAndGet()\n    }}\n    unsafe fun run(): i32 {{\n{body}    }}\n"));
    assert_clean(&run("        val current = this.growAndGet()\n        return current.cap()\n"));
    assert_clean(&run("        val current = this.wrap()\n        return current.cap()\n"));
    assert_rejected(&run("        val old = this.a\n        val g = this.growAndGet()\n        return old.cap()\n"), RELOCATED_USE);
}

#[test]
fn every_alias_of_a_relocated_source_is_consumed_not_only_the_first() {
    // `b` and `c` both forward `a`; `bufGrow(&a)` relocates it: each copy is a T1 on its own `cap`.
    for used in ["b", "c"] {
        let f = findings_of(&gate_fixtures::forward_two_copies(used), "H.run");
        assert!(f.iter().all(|m| m.contains(RELOCATED_USE)), "{used}: {f:#?}");
        assert_eq!(f.len(), 1, "{used}: exactly the one use is rejected: {f:#?}");
    }
}

#[test]
fn a_buffer_alive_from_the_previous_iteration_stays_usable_when_the_site_allocates_again() {
    // `previous` holds the storage of the earlier iteration while `next` is a new one from the same site.
    assert_clean(&unsafe_method("    unsafe fun run(): i32 {\n        var previous = bufEmpty::<i32>()\n        var i = 0\n        while (i < 3) {\n            val next = bufAlloc::<i32>(arenaOf(this), 2)\n            val c = previous.cap()\n            previous = move next\n            i = i + 1\n        }\n        return 0\n    }\n"));
}

#[test]
fn a_join_of_two_fresh_allocations_is_a_fresh_allocation_on_every_path() {
    assert_clean(&unsafe_method("    unsafe fun run(): i32 {\n        var b = bufAlloc::<i32>(arenaOf(this), 2)\n        if (this.n > 0) { b = bufAlloc::<i32>(arenaOf(this), 4) }\n        val selected = move b\n        this.a = move selected\n        return 0\n    }\n"));
}

#[test]
fn a_result_saved_from_the_previous_execution_of_a_call_site_stays_usable() {
    // Both results live in the receiver's arena: the second call does not consume the first.
    let body = format!("{H0}        var saved = h.fresh(1)\n        var i = 0\n        while (i < 2) {{\n            val r = h.fresh(2)\n            val c = saved.cap()\n            saved = move r\n            i = i + 1\n        }}");
    assert_clean(&buf_program("", "", &body));
}

#[test]
fn a_buffer_relocated_by_a_grow_cannot_be_passed_to_a_call() {
    let src = unsafe_method("    unsafe fun run(): i32 {\n        val b = bufAlloc::<i32>(arenaOf(this), 2)\n        val g = bufGrow(&b, 4)\n        return this.take(b)\n    }\n    unsafe fun take(x: Buf<i32>): i32 {\n        return x.cap()\n    }\n");
    assert_rejected(&src, "is passed to a call but names a buffer whose storage may have been relocated");
}

#[test]
fn a_live_buffer_may_be_passed_to_a_call() {
    assert_clean(&unsafe_method("    unsafe fun run(): i32 {\n        val b = bufAlloc::<i32>(arenaOf(this), 2)\n        return this.take(b)\n    }\n    unsafe fun take(x: Buf<i32>): i32 {\n        return x.cap()\n    }\n"));
}

#[test]
fn growing_a_fresh_buffer_does_not_consume_an_argument_buffer_that_existed_before_it() {
    // `incoming` is a parameter: its storage predates `scratch`, so growing `scratch` cannot have relocated it.
    assert_clean(&unsafe_method("    unsafe fun run(): i32 {\n        return this.work(bufAlloc::<i32>(arenaOf(this), 1))\n    }\n    unsafe fun work(incoming: Buf<i32>): i32 {\n        val scratch = bufAlloc::<i32>(arenaOf(this), 1)\n        val grown = bufGrow(&scratch, 2)\n        return incoming.cap()\n    }\n"));
}

/// Rewrites every bare use of the locals named in `names` to the same place through `Deref` alone, which LLVM lowers to the
/// same address and type: the shape of a buffer place the canonical classification must treat as the local itself.
fn deref_named(names: &'static [&'static str]) -> impl Fn(&mut bork::mir::Body) {
    use bork::mir::{Operand, Place, Proj, Rvalue, StmtKind, TermKind};
    move |b| {
        let hit: Vec<_> = b.locals.iter().enumerate().filter(|(_, l)| l.name.as_deref().is_some_and(|n| names.contains(&n))).map(|(i, _)| bork::mir::Local(i as u32)).collect();
        let fix = |p: &mut Place| {
            if p.proj.is_empty() && hit.contains(&p.local) {
                p.proj.push(Proj::Deref);
            }
        };
        let fix_op = |o: &mut Operand| {
            if let Operand::Copy(p) | Operand::Move(p) | Operand::Reborrow(p) = o {
                fix(p);
            }
        };
        for blk in b.blocks.iter_mut() {
            for s in blk.stmts.iter_mut() {
                match &mut s.kind {
                    StmtKind::Assign(d, Rvalue::Use(o)) => {
                        fix(d);
                        fix_op(o);
                    }
                    StmtKind::Move { dst, src } => {
                        fix(dst);
                        fix(src);
                    }
                    StmtKind::Intrinsic { dst, args, .. } => {
                        dst.iter_mut().for_each(&fix);
                        args.iter_mut().for_each(&fix_op);
                    }
                    _ => {}
                }
            }
            if let Some(t) = &mut blk.term {
                if let TermKind::Call { args, .. } = &mut t.kind {
                    args.iter_mut().for_each(&fix_op);
                }
            }
        }
    }
}

#[test]
fn a_buffer_operand_reached_through_deref_alone_passes_the_full_gate_like_the_bare_local() {
    // `SlotLoad` on `*b`: the structural check used to reject it as an operand of unknown element type.
    let src = unsafe_method("    unsafe fun run(): i32 {\n        val b = bufAlloc::<i32>(arenaOf(this), 2)\n        slotStore(&b, 0, 7)\n        return slotLoad(&b, 0)\n    }\n");
    assert_eq!(findings(&src), Vec::<String>::new());
    let f = findings_with(&src, deref_named(&["b"]));
    assert_eq!(f, Vec::<String>::new(), "the same program with `*b` is accepted too");
}

#[test]
fn a_relocated_buffer_read_through_deref_alone_is_rejected_by_the_full_gate() {
    let src = unsafe_method("    unsafe fun run(): i32 {\n        val b = bufAlloc::<i32>(arenaOf(this), 2)\n        val g = bufGrow(&b, 4)\n        return slotLoad(&b, 0)\n    }\n");
    assert!(findings(&src).iter().any(|m| m.contains("T1")), "bare baseline");
    let f = findings_with(&src, deref_named(&["b"]));
    assert!(f.iter().any(|m| m.contains("T1") && m.contains("relocated")), "{f:#?}");
}

#[test]
fn a_whole_buffer_definition_through_deref_alone_drops_the_previous_ownership() {
    // `b` starts as an empty buffer (owned by nothing); `b = move incoming` replaces it with a buffer of unknown owner.
    let src = unsafe_method("    unsafe fun run(): i32 {\n        return this.work(bufAlloc::<i32>(arenaOf(this), 1))\n    }\n    unsafe fun work(incoming: Buf<i32>): i32 {\n        var b = bufEmpty::<i32>()\n        b = move incoming\n        this.a = move b\n        return 0\n    }\n");
    let reject = "without a proof that its owner is that object's arena";
    assert!(findings(&src).iter().any(|m| m.contains(reject)), "bare baseline: {:#?}", findings(&src));
    let f = findings_with(&src, deref_named(&["b"]));
    assert!(f.iter().any(|m| m.contains(reject)), "a stale `Empty` owner must not survive `*b = incoming`: {f:#?}");
}

/// Runs the statement that moves a local twice (the second one reads what the first moved).
fn move_twice(b: &mut bork::mir::Body) {
    for blk in b.blocks.iter_mut() {
        let mut out = Vec::new();
        for s in blk.stmts.drain(..) {
            let dup = matches!(&s.kind, bork::mir::StmtKind::Move { .. } | bork::mir::StmtKind::Assign(_, bork::mir::Rvalue::Use(bork::mir::Operand::Move(_)))).then(|| s.clone());
            out.push(s);
            out.extend(dup);
        }
        blk.stmts = out;
    }
}

#[test]
fn a_buffer_moved_through_deref_alone_is_moved() {
    // The structural init/move pass: `move *b` moves `b`, so a second read is flagged exactly as for the bare local.
    let src = unsafe_method("    unsafe fun run(): i32 {\n        val b = bufAlloc::<i32>(arenaOf(this), 2)\n        this.a = move b\n        return 0\n    }\n");
    let flagged = |f: &[String]| f.iter().any(|m| m.contains("read after it was moved"));
    assert!(flagged(&findings_with(&src, move_twice)), "bare baseline: {:#?}", findings_with(&src, move_twice));
    let f = findings_with(&src, |b| {
        deref_named(&["b"])(b);
        move_twice(b);
    });
    assert!(flagged(&f), "{f:#?}");
}

#[test]
fn a_grown_field_of_one_class_does_not_consume_a_same_index_field_of_another_class() {
    assert_clean(&gate_fixtures::case4_other_class());
}

#[test]
fn a_same_index_field_of_another_class_can_be_read_after_a_grow() {
    assert_clean(&gate_fixtures::case4_other_class_read());
}

#[test]
fn a_grown_field_of_the_same_class_still_rejects_a_same_index_field_through_an_alias() {
    assert_rejected(&gate_fixtures::case4_same_class_alias(), "is passed to a call but names a buffer whose storage may have been relocated");
}

#[test]
fn a_local_loaded_from_a_same_index_field_of_another_class_survives_a_grow() {
    let src = gate_fixtures::case4_other_class_local();
    assert!(src.contains("val ol = other.buf") && src.contains("return ol.cap()"), "{src}");
    assert_clean(&src);
}

#[test]
fn a_nested_field_projection_is_not_dead_when_only_an_unrelated_field_was_relocated() {
    // #440 case 5: `this.child.buf` (class Child, field buf) is unrelated to `this.scratch` (class H, field scratch).
    assert_clean(&gate_fixtures::case5_nested());
}

#[test]
fn a_grow_through_a_holder_alias_rejects_the_nested_read_of_the_same_field() {
    assert_rejected(&gate_fixtures::case5_alias_then_nested(), "names a buffer whose storage may have been relocated");
}

#[test]
fn a_grow_through_a_nested_place_rejects_the_read_through_a_holder_alias() {
    assert_rejected(&gate_fixtures::case5_nested_then_alias(), "names a buffer whose storage may have been relocated");
}

#[test]
fn ordered_roots_in_each_iteration() {
    assert_clean(gate_fixtures::LOOP_CONTROL);
    assert_clean(gate_fixtures::LOOP_ROOT);
}

const RELAY: &str = "class Marker { id: i32 }\nclass Node { id: i32 }\n\
fun relay(x: ArenaRef<Node>): ArenaRef<Node> { return x }\n\
fun read(x: ArenaRef<Node>): i32 { return if val n = x { n.id } else { 0 } }\n\
fun main(): i32 {\n    val m: ArenaRef<Marker> = Marker(3)\n    val x: ArenaRef<Node> = Node(7)\n    val y = relay(x)\n    return read(y)\n}\n";

/// #426.1a: a `Ref` returned from a call may only come from the arguments the callee's summary names, so `relay(x)` is not
/// judged against the unrelated scoped arena of `m`.
#[test]
fn a_relay_does_not_target_an_unrelated_scoped_marker() {
    assert!(gate_fixtures::body_names(RELAY).iter().any(|n| n == "relay"));
    assert_clean(RELAY);
    assert_rejected_at_call(RELAY, scope_node, "relay", "passed to a call");
}

/// #474: the same as for `ArenaRef`, for the plain `Ref` spelling. With only `Marker` scoped, `Ref<Node>` passes as `Arg(0)`.
#[test]
fn a_ref_relay_does_not_target_an_unrelated_scoped_marker() {
    let src = RELAY.replace("ArenaRef<Node>", "Ref<Node>");
    assert_ne!(src, RELAY);
    assert!(gate_fixtures::body_names(&src).iter().any(|n| n == "relay"));
    assert_clean(&src);
    assert_eq!(findings_with(&src, scope_marker), Vec::<String>::new());
    assert_rejected_at_call(&src, scope_node, "relay", "passed to a call");
}

const RELAY_ARG_OR_NONE: &str = "class Marker { id: i32 }\nclass Node { id: i32 }\n\
fun relay(x: ArenaRef<Node>, useX: bool): ArenaRef<Node> {\n    if (useX) { return x }\n    return None\n}\n\
fun read(x: ArenaRef<Node>): i32 { return if val n = x { n.id } else { 0 } }\n\
fun main(): i32 {\n    val m: ArenaRef<Marker> = Marker(3)\n    val x: ArenaRef<Node> = Node(7)\n    val y = relay(x, true)\n    val z = relay(x, false)\n    return read(y) + read(z)\n}\n";

/// #474: with only `Marker` scoped, `read(y)` and `read(z)` pass only if the two returns of `relay` (the argument, or `None`)
/// summarize to `Arg(0)` (`x`'s arena, not scoped). Without that summary the target is unknown and both `read` calls are rejected as
/// "Ref may point into scoped arena ... passed to call". No `scope_node` here: it would give four findings for two `relay`
/// and two `read` calls, a weaker "any" assertion than the summary check in `lease.rs`.
#[test]
fn a_relay_arg_or_none_does_not_pick_up_the_marker() {
    assert!(gate_fixtures::body_names(RELAY_ARG_OR_NONE).iter().any(|n| n == "relay"));
    assert_clean(RELAY_ARG_OR_NONE);
    assert_eq!(findings_with(RELAY_ARG_OR_NONE, scope_marker), Vec::<String>::new());
}

const FRESH: &str = "class Marker { id: i32 }\nclass Node { id: i32 }\nclass Context { m: ArenaRef<Marker> }\n\
fun make(c: Context): ArenaRef<Node> { return Node(4) }\n\
fun read(x: ArenaRef<Node>): i32 { return if val n = x { n.id } else { 0 } }\n\
fun main(): i32 {\n    val m: ArenaRef<Marker> = Marker(3)\n    val c = Context(m)\n    val y = make(c)\n    return read(y)\n}\n";

/// #426.1a B2: a `Ref` the callee allocated in its own non-scoped arena and re-homed to the result sink is no scoped arena of
/// the caller, whatever the argument holds.
#[test]
fn a_fresh_free_result_is_not_judged_against_a_scoped_marker() {
    assert!(gate_fixtures::body_names(FRESH).iter().any(|n| n == "make"));
    assert_clean(FRESH);
}

const FRESH_OBSERVED: &str = "class Marker { id: i32 }\nclass Node { id: i32 }\nclass Context { m: ArenaRef<Marker> }\n\
fun make(c: Context): ArenaRef<Node> { return Node(4) }\n\
fun show(n: &Node): i32 { return n.id }\n\
fun main(): i32 {\n    val m: ArenaRef<Marker> = Marker(3)\n    val c = Context(m)\n    val y = make(c)\n    return if val n = y { show(&n) } else { 0 }\n}\n";

/// #426.1a B2: `FreshFree` says where the result is not, never that it is protected: dropping the observation before a
/// collection point still gives an SP finding, while the same point under the active observation is clean.
#[test]
fn a_fresh_free_result_stays_unprotected_after_its_observation_is_released() {
    assert_unprotected_after_release(FRESH_OBSERVED);
}

/// #473: after the observation is registered, `release` inserts an `ObservationRelease` and then a `CollectionSafepoint` in
/// `main`. The active observation protects the payload (clean); once it is released the payload handle is unprotected.
fn observation_edit(release: bool) -> impl Fn(&mut bork::mir::Body) {
    use bork::mir::StmtKind;
    move |b: &mut bork::mir::Body| {
        if b.name != "main" {
            return;
        }
        let (bi, si) = b.blocks.iter().enumerate().find_map(|(i, k)| k.stmts.iter().position(|s| matches!(s.kind, StmtKind::ObservationRegister { .. })).map(|j| (i, j))).expect("an observation");
        let StmtKind::ObservationRegister { obs, .. } = b.blocks[bi].stmts[si].kind.clone() else { unreachable!() };
        let t = b.blocks[bi].stmts[si].clone();
        let mut at = si + 1;
        if release {
            b.blocks[bi].stmts.insert(at, bork::mir::Statement { kind: StmtKind::ObservationRelease(obs), ..t.clone() });
            at += 1;
        }
        b.blocks[bi].stmts.insert(at, bork::mir::Statement { kind: StmtKind::CollectionSafepoint, ..t });
    }
}

fn assert_unprotected_after_release(src: &str) {
    assert_eq!(findings_with(src, observation_edit(false)), Vec::<String>::new());
    let hits = findings_with(src, observation_edit(true));
    assert!(hits.iter().any(|m| m.contains("SP: payload handle") && m.contains("after the safepoint")), "{hits:?}");
}

const FRESH_NO_ARGS: &str = "class Node { id: i32 }\n\
fun make(): ArenaRef<Node> { return Node(4) }\n\
fun show(n: &Node): i32 { return n.id }\n\
fun main(): i32 {\n    val y = make()\n    return if val n = y { show(&n) } else { 0 }\n}\n";

const FRESH_SCALAR_ARG: &str = "class Node { id: i32 }\n\
fun make(v: i32): ArenaRef<Node> { return Node(v) }\n\
fun show(n: &Node): i32 { return n.id }\n\
fun main(): i32 {\n    val y = make(4)\n    return if val n = y { show(&n) } else { 0 }\n}\n";

/// #473: a hidden result sink is where the handle is materialised, not proof about the target: no strong root protects it.
#[test]
fn a_fresh_free_result_without_ref_args_stays_unprotected_after_release() {
    assert_unprotected_after_release(FRESH_NO_ARGS);
}

#[test]
fn a_fresh_free_result_with_a_scalar_arg_stays_unprotected_after_release() {
    assert_unprotected_after_release(FRESH_SCALAR_ARG);
}

const FRESH_BUF_STORE: &str = "class H {\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }\n}\n\
class Node { buf: Buf<i32> }\n\
unsafe fun make(): ArenaRef<Node> { return Node(bufEmpty::<i32>()) }\n\
fun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val y = make()\n        if val n = y {\n            n.buf = h.fresh(2)\n        }\n        return 0\n    }\n}\n";

/// #472: `make` returns a result with the `FreshFree` summary. Historically `ef25337` over `8d670ec` made `FreshFree`
/// an unnamed arena in `call_ref_target`; merged to main via #475 (`0379cdf`, #473). `Observe` must not record the
/// caller's lexical arena as the object's owner, so storing a caller-lexical buffer into a field of that result is rejected.
#[test]
fn a_caller_lexical_buffer_cannot_be_stored_into_a_fresh_free_result() {
    assert!(gate_fixtures::body_names(FRESH_BUF_STORE).iter().any(|n| n == "make"));
    let f = findings(FRESH_BUF_STORE);
    assert_eq!(f.len(), 1, "{f:#?}");
    assert!(f[0].starts_with("fn main: ") && f[0].contains(NO_OWNER), "{f:#?}");
}

const RELAY_OBSERVED: &str = "class Marker { id: i32 }\nclass Node { id: i32 }\n\
fun relay(x: ArenaRef<Node>): ArenaRef<Node> { return x }\n\
fun show(n: &Node): i32 { return n.id }\n\
fun main(): i32 {\n    val m: ArenaRef<Marker> = Marker(3)\n    val x: ArenaRef<Node> = Node(7)\n    val y = relay(x)\n    return if val n = y { show(&n) } else { 0 }\n}\n";

/// #473: `relay` returns `Arg(0)`, so the result is judged by the target of `x`, not by the hidden sink.
#[test]
fn a_relay_result_is_judged_by_its_argument_target_after_release() {
    assert_eq!(findings_with(RELAY_OBSERVED, observation_edit(false)), Vec::<String>::new());
    assert_eq!(findings_with(RELAY_OBSERVED, observation_edit(true)), Vec::<String>::new());
}

/// #426.1a: a `None` literal argument has no target, so `relay(None)` is not judged against an unrelated scoped marker either.
#[test]
fn a_relay_of_a_none_literal_keeps_an_empty_target() {
    let src = RELAY.replace("val x: ArenaRef<Node> = Node(7)\n    val y = relay(x)", "val y = relay(None)");
    assert_ne!(src, RELAY);
    assert!(gate_fixtures::body_names(&src).iter().any(|n| n == "relay"));
    assert_clean(&src);
    // With the arena of `m` scoped, an unknown result would be rejected at `read(y)`; an empty target is not.
    assert_eq!(findings_with(&src, scope_node), Vec::<String>::new());
}

/// Like `scope_node`, but only the arena `main` allocates its `Marker` in: `x` and the `relay` result stay unscoped. Fails when
/// `main` has no such allocation or arena creation, so it cannot silently edit nothing.
fn scope_marker(b: &mut bork::mir::Body) {
    use bork::mir::{AllocKind, ArenaTarget, StmtKind};
    if b.name != "main" {
        return;
    }
    let stmts = || b.blocks.iter().flat_map(|k| k.stmts.iter());
    let arena = stmts().find_map(|s| match &s.kind {
        StmtKind::Alloc { kind: AllocKind::Object { class }, arena: ArenaTarget::Fresh(n), .. } if class == "Marker" => Some(*n),
        _ => None,
    });
    let arena = arena.expect("main allocates the Marker in a fresh arena");
    let create = b.blocks.iter_mut().flat_map(|k| k.stmts.iter_mut()).find_map(|s| match &mut s.kind {
        StmtKind::ArenaCreateDynamic { dst, parent, scoped } if dst.0 == arena => Some((parent, scoped)),
        _ => None,
    });
    let (parent, scoped) = create.expect("main creates the Marker's arena");
    (*parent, *scoped) = (ArenaTarget::Current, true);
}

/// #426.1a: with only the unrelated `Marker` arena scoped, `read(relay(x))` needs the summary to pass.
#[test]
fn a_relay_of_a_non_scoped_ref_passes_beside_a_scoped_marker() {
    assert_eq!(findings_with(RELAY, scope_marker), Vec::<String>::new());
}

const PRESENCE_ARRAY: &str = "class Holder { values: [i32; 2] }\nfun make(): ArenaRef<Holder> { return Holder([11, 22]) }\n\
fun main() {\n    val reference = make()\n    val fallback = [0, 0]\n    val values = when reference {\n        Some(holder) => {\n            val other = make()\n            when other {\n                Some(inner) => { inner.values }\n                None => { fallback }\n            }\n        }\n        None => { fallback }\n    }\n    {\n        val overwrite = [99, 99]\n        println(overwrite[0])\n    }\n    println(values[1])\n}\n";

/// #473: an array a presence arm reads out of the observed payload is copied into the result arena, and that handle-free copy
/// owes nothing to the observation that ends with the arm, so the program is accepted although `make()` proves no target.
#[test]
fn an_array_copied_out_of_an_observed_payload_needs_no_observation() {
    assert_clean(PRESENCE_ARRAY);
}

const PRESENCE_STRING: &str = "class Holder { value: String }\nfun make(): ArenaRef<Holder> { return Holder(\"hello\") }\n\
fun main() {\n    val reference = make()\n    val text = when reference {\n        Some(h) => { h.value }\n        None => { \"fallback\" }\n    }\n    val other = make()\n    println(text)\n}\n";

/// #473 review: a `String` a presence arm reads out of the observed payload is copied like an array, so it needs no pin.
#[test]
fn a_string_copied_out_of_an_observed_payload_needs_no_observation() {
    assert_clean(PRESENCE_STRING);
}

// ---- #467 C1: `Forwarded` buffer results ----

const RELOCATED_USE: &str = "names a buffer whose storage may have been relocated";
const PASSED_RELOCATED: &str = "is passed to a call but names a buffer whose storage may have been relocated";

/// The findings of function `name` only (`fn H.run: ...`), so a clean helper and the one expected error are told apart.
fn findings_of(src: &str, name: &str) -> Vec<String> {
    findings(src).into_iter().filter(|m| m.starts_with(&format!("fn {name}:"))).collect()
}

fn assert_reachable(src: &str, names: &[&str]) {
    let bodies = gate_fixtures::body_names(src);
    for n in names {
        assert!(bodies.iter().any(|b| b == n), "{n} must survive monomorphization: {bodies:?}");
    }
}

#[test]
fn a_forwarded_buffer_keeps_its_owner_when_the_receiver_is_in_another_arena() {
    assert_clean(&gate_fixtures::forward_foreign_receiver("h"));
    // Control: the receiver of the other arena does not own `b`.
    assert_rejected(&gate_fixtures::forward_foreign_receiver("h2"), "OwnerMismatch");
}

#[test]
fn a_forwarded_buffer_may_be_published_once() {
    assert_reachable(&gate_fixtures::forward(), &["H.same"]);
    assert_clean(&gate_fixtures::forward());
}

#[test]
fn a_forwarded_buffer_is_the_argument_storage_so_its_old_alias_dies_with_a_grow() {
    let src = gate_fixtures::forward_after();
    assert_reachable(&src, &["H.same", "H.run"]);
    let f = findings(&src);
    assert_eq!(f.len(), 1, "{f:#?}");
    assert!(f[0].starts_with("fn H.run:") && f[0].contains(RELOCATED_USE), "{f:#?}");
    assert_eq!(findings_of(&src, "H.same"), Vec::<String>::new());
}

#[test]
fn a_second_forwarded_copy_is_rejected_after_the_original_grew() {
    let f = findings_of(&gate_fixtures::forward_copies(), "H.run");
    assert_eq!(f.len(), 1, "{f:#?}");
    assert!(f[0].contains(RELOCATED_USE), "{f:#?}");
}

#[test]
fn a_wrapper_over_a_forwarding_callee_forwards_too() {
    let src = gate_fixtures::forward_wrapper();
    assert_reachable(&src, &["H.same", "H.wrap"]);
    assert_clean(&src);
}

#[test]
fn a_copy_of_a_parameter_keeps_its_entry() {
    assert_clean(&gate_fixtures::forward_copy_param(false));
    let f = findings(&gate_fixtures::forward_copy_param(true));
    assert_eq!(f.iter().filter(|m| m.contains(NOT_NEW)).count(), 1, "only the second publication: {f:#?}");
}

#[test]
fn growing_an_independent_buffer_keeps_a_forwarded_one_valid() {
    assert_clean(&gate_fixtures::forward_independent());
}

#[test]
fn a_forwarded_buffer_published_twice_is_rejected_on_the_second_publication_only() {
    assert_clean(&gate_fixtures::forward_publish(false));
    let f = findings(&gate_fixtures::forward_publish(true));
    assert_eq!(f.iter().filter(|m| m.contains(NOT_NEW)).count(), 1, "{f:#?}");
    assert_eq!(f.len(), 1, "{f:#?}");
}

#[test]
fn a_wrapper_that_swaps_its_parameters_maps_the_forwarded_index() {
    let src = gate_fixtures::forward_entry_remapping("");
    assert_reachable(&src, &["H.pick", "H.swap"]);
    // `swap(a, c)` returns `a` (it hands `pick` the swapped pair): publishing `c` is independent, publishing `a` again is the
    // second publication.
    assert_clean(&gate_fixtures::forward_entry_remapping("        val t = S(c, bufEmpty::<i32>(), 0)"));
    let f = findings(&gate_fixtures::forward_entry_remapping("        val t = S(a, bufEmpty::<i32>(), 0)"));
    assert_eq!(f.iter().filter(|m| m.contains(NOT_NEW)).count(), 1, "{f:#?}");
}

#[test]
fn a_forwarded_result_does_not_restore_a_relocated_storage() {
    let f = findings_of(&gate_fixtures::forward_effect_interaction(), "H.run");
    assert!(f.iter().any(|m| m.contains(PASSED_RELOCATED)), "the relocated argument is rejected at the call: {f:#?}");
    assert!(f.iter().any(|m| m.contains(RELOCATED_USE) && !m.contains("passed to a call")), "and the result stays dead: {f:#?}");
}

#[test]
fn a_forwarded_field_keeps_the_identity_of_its_field() {
    // Growing the copy of `this.buf` kills the `S.buf` class only: `this.other` stays readable, `this.buf` does not.
    assert_clean(&gate_fixtures::forward_field("this.other"));
    let f = findings(&gate_fixtures::forward_field("this.buf"));
    assert!(f.iter().any(|m| m.contains(RELOCATED_USE)), "{f:#?}");
}

#[test]
fn a_holder_receiver_passed_to_a_forwarding_wrapper_still_leaks_its_buffer() {
    let src = gate_fixtures::forward_holder_receiver();
    assert_reachable(&src, &["H.same", "wrap"]);
    // `H.same` forwards (its receiver is not a leak: `this` is never passed on), but `wrap` hands `h`, which holds a `Buf`, to a call.
    assert_rejected(&src, NO_OWNER);
}

#[test]
fn a_forwarded_segmented_buffer_behaves_like_a_forwarded_buffer() {
    assert_reachable(&gate_fixtures::seg_forward_wrapper(false), &["H.same", "H.wrap"]);
    assert_clean(&gate_fixtures::seg_forward_wrapper(false));
    let f = findings(&gate_fixtures::seg_forward_wrapper(true));
    assert_eq!(f.iter().filter(|m| m.contains(NOT_NEW)).count(), 1, "{f:#?}");
}

/// The findings of `src` after `dest = args[arg]` was written into every call of `callee`: the shape `a = same(a)` the frontend
/// cannot express. Exactly one call must be rewritten, or the edit is an identity and the test proves nothing.
fn findings_with_retarget(src: &str, callee: &'static str, arg: usize) -> Vec<String> {
    let rewrites = std::cell::Cell::new(0);
    let f = findings_with(src, |b| {
        for blk in &mut b.blocks {
            if let Some(bork::mir::TermKind::Call { callee: c, args, dest, .. }) = blk.term.as_mut().map(|t| &mut t.kind) {
                if c == callee {
                    *dest = args[arg].place().expect("a place argument").clone();
                    rewrites.set(rewrites.get() + 1);
                }
            }
        }
    });
    assert_eq!(rewrites.get(), 1, "exactly one `{callee}` call is rewritten");
    f
}

#[test]
fn a_call_result_written_over_its_own_argument_keeps_the_storage_of_the_argument() {
    let src = gate_fixtures::forward_dest_is_argument(false);
    assert_clean(&src);
    // `a = same(a)`: the fresh, unpublished storage stays publishable, it is neither lost nor made fresh again.
    assert_eq!(findings_with_retarget(&src, "H.same", 1), Vec::<String>::new());
}

#[test]
fn a_call_result_written_over_a_relocated_argument_stays_relocated() {
    let src = gate_fixtures::forward_dest_is_argument(true);
    let f = findings_with_retarget(&src, "H.same", 1);
    assert!(f.iter().any(|m| m.starts_with("fn H.run:") && m.contains(RELOCATED_USE) && !m.contains("passed to a call")), "the snapshot must not revive the storage: {f:#?}");
}

// ---- #467 C2: owner requirements through calls ----

const GROW_OWNER: &str = "T1: BufGrow: the source buffer is not proven to be owned by the destination arena";

#[test]
fn an_empty_buffer_may_be_grown_and_an_owned_one_handed_to_dispatch() {
    for src in [gate_fixtures::empty_grow(), gate_fixtures::owned_mixed()] {
        assert_reachable(&src, &["H.expand", "H.run"]);
        assert_clean(&src);
    }
}

#[test]
fn an_empty_buffer_handed_to_a_callee_that_may_write_it_is_one_error_at_the_call_in_the_caller() {
    for (src, callee) in [(gate_fixtures::empty_mixed(false), "H.dispatch"), (gate_fixtures::empty_mixed(true), "H.dispatch_rev"), (gate_fixtures::joined_mixed(), "H.dispatch")] {
        assert_reachable(&src, &["H.expand", "H.write", callee, "H.run"]);
        let f = findings(&src);
        assert_eq!(f.len(), 1, "exactly one error: {f:#?}");
        assert!(f[0].starts_with("fn H.run:") && f[0].contains(&format!("call `{callee}`")) && f[0].contains("Strict") && f[0].contains("reason: Empty"), "{f:#?}");
        for helper in ["H.expand", "H.write", callee] {
            assert_eq!(findings_of(&src, helper), Vec::<String>::new(), "{helper} exports its requirement and stays clean");
        }
    }
}

#[test]
fn several_allocations_of_one_arena_are_one_owner_and_two_parameters_arenas_are_not() {
    assert_clean(&gate_fixtures::joined_same_arena_grow());
    let f = findings_of(&gate_fixtures::joined_different_arena_grow(), "H.run");
    assert_eq!(f.len(), 1, "{f:#?}");
    assert!(f[0].contains(GROW_OWNER) && f[0].contains("OwnerUnknown"), "{f:#?}");
}

#[test]
fn a_relocation_a_callee_makes_reaches_the_buffer_of_its_caller_also_through_a_wrapper() {
    for wrapper in [false, true] {
        let src = gate_fixtures::after(wrapper);
        assert_reachable(&src, &["H.expand", "H.run"]);
        let f = findings(&src);
        assert_eq!(f.len(), 1, "only the use after the call: {f:#?}");
        assert!(f[0].starts_with("fn H.run:") && f[0].contains(RELOCATED_USE), "{f:#?}");
    }
}

#[test]
fn a_buffer_of_one_arena_handed_to_a_callee_that_grows_it_in_another_is_rejected_at_the_call() {
    let src = gate_fixtures::cross();
    assert_reachable(&src, &["H.extend", "main"]);
    let f = findings(&src);
    assert_eq!(f.len(), 1, "{f:#?}");
    for needle in ["fn main:", "T1: call `H.extend`", "AllowEmpty", "OwnerMismatch", "owner:", "storage:"] {
        assert!(f[0].contains(needle), "{needle}: {f:#?}");
    }
    assert_eq!(findings_of(&src, "H.extend"), Vec::<String>::new());
}

#[test]
fn a_requirement_a_body_cannot_export_stays_an_error_in_that_body() {
    for (src, name) in [(gate_fixtures::recursive_owner_requirement(), "H.again"), (gate_fixtures::mutual_recursive_owner_requirement(), "H.ping"), (gate_fixtures::no_return_owner_requirement(), "H.never")] {
        assert_reachable(&src, &[name]);
        let f = findings_of(&src, name);
        assert_eq!(f.len(), 1, "{f:#?}");
        assert!(f[0].contains(GROW_OWNER) && f[0].contains("does not export its contract"), "{f:#?}");
    }
}

// ---- #467 C2: growth through fields ----

fn assert_field(call: &str, use_: &str, rejected: bool) {
    let src = gate_fixtures::field_effect(call, use_);
    assert_reachable(&src, &["F.run"]);
    let f = findings(&src);
    if rejected {
        // A read through `this.buf` reports the place and the loaded temporary: at least one, and only the use of the dead buffer.
        assert!(!f.is_empty() && f.len() <= 2, "{call} then {use_}: {f:#?}");
        assert!(f.iter().all(|m| m.starts_with("fn F.run:") && m.contains(RELOCATED_USE)), "{f:#?}");
    } else {
        assert_eq!(f, Vec::<String>::new(), "{call} then {use_}");
    }
}

#[test]
fn growth_through_a_field_kills_the_old_alias_in_the_caller_whatever_the_callee_returns() {
    assert_field("this.grow()", "old.cap()", true);
    assert_field("val r = this.grow_n()", "old.cap()", true);
    assert_field("this.maybe(flag)", "old.cap()", true);
}

#[test]
fn a_callee_that_only_reads_or_grows_its_own_buffer_leaves_the_aliases_of_the_caller_alone() {
    assert_field("this.peek()", "old.cap()", false);
    assert_field("this.mk()", "old.cap()", false);
}

#[test]
fn a_rebound_field_is_read_afresh_and_a_lost_one_is_not() {
    assert_field("this.grow()", "this.buf.cap()", false);
    assert_field("this.lose()", "this.buf.cap()", true);
}

#[test]
fn growth_travels_through_wrappers_that_return_nothing_or_a_scalar_and_a_local_growth_does_not() {
    assert_field("this.wrap_unit()", "old.cap()", true);
    assert_field("val r = this.wrap_scalar()", "old.cap()", true);
    assert_field("val r = this.wrap_mk()", "old.cap()", false);
    assert_field("this.wrap_unit()", "this.buf.cap()", false);
}

#[test]
fn a_call_with_no_contract_that_may_reach_a_buffer_is_assumed_to_grow_it() {
    assert_field("this.rec(2)", "old.cap()", true);
}

#[test]
fn a_rebound_callee_does_not_revive_a_field_the_caller_already_relocated() {
    let src = gate_fixtures::field_effect("val g = bufGrow(&old, 4)\n        this.grow()", "this.buf.cap()");
    let f = findings_of(&src, "F.run");
    assert!(!f.is_empty() && f.iter().all(|m| m.contains(RELOCATED_USE)), "{f:#?}");
}

#[test]
fn a_forwarded_result_stays_consumed_when_its_argument_was_consumed_only_as_an_alias() {
    let src = gate_fixtures::forward_consumed_alias();
    assert_reachable(&src, &["H.same", "H.two"]);
    let f = findings_of(&src, "H.two");
    assert!(f.iter().any(|m| m.contains(RELOCATED_USE) && !m.contains("passed to a call")), "the use of the forwarded result is rejected, not only the call: {f:#?}");
}

/// #470: the owner of a class value read out of a field (`a.child`) is the dynamic arena of the `Child` (B), not the arena of the
/// holder (A, `Parent`). The store `a.child.next = n` is a counted lease from B into the scoped arena of `n`; B is newer than it, so
/// the lease is excused by the order, but only if the verifier proves that the value read from `p`'s field lives in B.
const FIELD_OWNER_IN_ANOTHER_ARENA: &str = "class Node { value: i32 }\nclass Child { next: ArenaRef<Node> }\nclass Parent { child: Child }\nclass Holder { c: ArenaRef<Child> }\n\
fun main(): i32 {\n    val hr: ArenaRef<Child> = Child()\n    val h = Holder(hr)\n    var total = 0\n    if (true) {\n        val n: ArenaRef<Node> = Node(42)\n        var child = Child()\n        val cr: ArenaRef<Child> = child\n        h.c = cr\n        val p: ArenaRef<Parent> = Parent(child)\n        if val (a = p, b = p) {\n            a.child.next = n\n        }\n        total = 1\n    }\n    return total\n}\n";

/// The dynamic arena of the `nth` allocation of `class` in `main` (statement order), made in a fresh arena.
fn arena_of(b: &bork::mir::Body, class: &str, nth: usize) -> bork::mir::Local {
    let all: Vec<_> = b
        .blocks
        .iter()
        .flat_map(|k| &k.stmts)
        .filter_map(|s| match &s.kind {
            bork::mir::StmtKind::Alloc { kind: bork::mir::AllocKind::Object { class: c }, arena: bork::mir::ArenaTarget::Fresh(a), .. } if c == class => Some(bork::mir::Local(*a)),
            _ => None,
        })
        .collect();
    all.get(nth).copied().unwrap_or_else(|| panic!("allocation {nth} of {class} in a fresh arena: {all:?}"))
}

/// The planner moves `n` to an arena of the root, which `Conf` does not judge, because `child` (B) outlives it. Edit the plan back
/// (as `scope_node` does): `n` lives in a scoped arena of its region, and B, made after it, is the newer owner of the lease.
fn scope_the_node_arena(b: &mut bork::mir::Body) {
    if b.name != "main" {
        return;
    }
    let node = arena_of(b, "Node", 0);
    for s in b.blocks.iter_mut().flat_map(|k| k.stmts.iter_mut()) {
        if let bork::mir::StmtKind::ArenaCreateDynamic { dst, parent, scoped, .. } = &mut s.kind {
            if *dst == node {
                (*parent, *scoped) = (bork::mir::ArenaTarget::Current, true);
            }
        }
    }
}

#[test]
fn field_owner_in_another_dynamic_arena() {
    let (_, bodies) = bodies_with(FIELD_OWNER_IN_ANOTHER_ARENA, scope_the_node_arena);
    let main = bodies.iter().find(|b| b.name == "main").unwrap();
    // Shape: the holder (A), the value read out of its field (B) and the target (n) are three distinct dynamic arenas, A and B made
    // by `ArenaCreateDynamic`; the program stores `Child` into `Parent.child` and loads it back before the observed store.
    // `Child` is allocated twice: `hr`'s (0) and the one `Parent(child)` stores (1).
    let (a, b, n) = (arena_of(main, "Parent", 0), arena_of(main, "Child", 1), arena_of(main, "Node", 0));
    assert!(a != b && b != n && a != n, "{a:?} {b:?} {n:?}");
    let stmts: Vec<_> = main.blocks.iter().flat_map(|k| &k.stmts).collect();
    for d in [a, b] {
        assert!(stmts.iter().any(|s| matches!(&s.kind, bork::mir::StmtKind::ArenaCreateDynamic { dst, .. } if *dst == d)));
    }
    let is_field = |p: &bork::mir::Place| matches!(p.proj.as_slice(), [bork::mir::Proj::Field(0)] | [bork::mir::Proj::Deref, bork::mir::Proj::Field(0)]);
    let store = stmts.iter().any(|s| matches!(&s.kind, bork::mir::StmtKind::Assign(d, bork::mir::Rvalue::Use(bork::mir::Operand::Copy(src))) if is_field(d) && src.is_bare()));
    let load = stmts.iter().any(|s| matches!(&s.kind, bork::mir::StmtKind::Assign(d, bork::mir::Rvalue::Use(bork::mir::Operand::Copy(src))) if d.is_bare() && is_field(src)));
    assert!(store && load, "a field store and a field load of a class value");
    // Conf must decide this case: the target `n` is in a scoped arena (after the plan edit), and the `Store`'s owner is the local
    // this load defines, in a dynamic arena (B) other than the holder's (A).
    assert!(stmts.iter().any(|s| matches!(&s.kind, bork::mir::StmtKind::ArenaCreateDynamic { dst, scoped: true, .. } if *dst == n)), "n is scoped");
    let loaded: Vec<_> = stmts
        .iter()
        .filter_map(|s| match &s.kind {
            bork::mir::StmtKind::Assign(d, bork::mir::Rvalue::Use(bork::mir::Operand::Copy(src))) if d.is_bare() && is_field(src) => Some(d.local),
            _ => None,
        })
        .collect();
    assert!(stmts.iter().any(|s| matches!(&s.kind, bork::mir::StmtKind::Ref(bork::mir::RefOp::Store { owner: bork::mir::ArenaTarget::ObjectArena(l), .. }) if loaded.contains(l))), "the store is owned by the loaded handle {loaded:?}");
    assert_clean_with(FIELD_OWNER_IN_ANOTHER_ARENA, scope_the_node_arena);
}

fn assert_clean_with(source: &str, edit: impl Fn(&mut bork::mir::Body)) {
    assert_eq!(findings_with(source, edit), Vec::<String>::new());
}

#[test]
fn the_ordinary_pipeline_lends_the_handle_read_from_a_field_to_create() {
    // #470, no plan edit: `a.child.next = n` is lowered as store `Parent.child = child`, load `x = holder.child`, then
    // `ref_create source=object_arena(x)`, and the verifier accepts it. The target is a plain `var` (not an `ArenaRef`), so the
    // store needs a `Create` from the handle read out of the field.
    let source = FIELD_OWNER_IN_ANOTHER_ARENA.replace("val n: ArenaRef<Node> = Node(42)", "var n = Node(42)");
    let (tcx, bodies) = bodies_with(&source, |_| {});
    let main = bodies.iter().find(|b| b.name == "main").unwrap();
    let stmts: Vec<_> = main.blocks.iter().flat_map(|k| &k.stmts).collect();
    let class_of = |l: bork::mir::Local| main.local(l).and_then(|d| tcx.class_def(tcx.deref_ty(d.ty))).map(|c| tcx.class_name(c).to_string());
    let is_parent = |l: bork::mir::Local| class_of(l).as_deref() == Some("Parent");
    let child_field = |p: &bork::mir::Place| is_parent(p.local) && matches!(p.proj.as_slice(), [bork::mir::Proj::Field(0)] | [bork::mir::Proj::Deref, bork::mir::Proj::Field(0)]);
    // `Parent.child = child` (a store into the `Parent` field, never `Holder.c`) and `x = holder.child`.
    let stores = stmts.iter().filter(|s| matches!(&s.kind, bork::mir::StmtKind::Assign(d, bork::mir::Rvalue::Use(bork::mir::Operand::Copy(src))) if child_field(d) && src.is_bare() && class_of(src.local).as_deref() == Some("Child"))).count();
    let loaded: Vec<_> = stmts
        .iter()
        .filter_map(|s| match &s.kind {
            bork::mir::StmtKind::Assign(d, bork::mir::Rvalue::Use(bork::mir::Operand::Copy(src))) if d.is_bare() && child_field(src) && class_of(d.local).as_deref() == Some("Child") => Some(d.local),
            _ => None,
        })
        .collect();
    let created_from_load = stmts.iter().any(|s| matches!(&s.kind, bork::mir::StmtKind::Ref(bork::mir::RefOp::Create { source: bork::mir::ArenaTarget::ObjectArena(l), .. }) if loaded.contains(l)));
    assert!(stores == 1 && created_from_load, "stores {stores}, loads {loaded:?}");
    // The holder and the `Child` it stores (the second `Child`, `hr`'s is the first) are two distinct dynamic arenas of this run.
    let (a, b) = (arena_of(main, "Parent", 0), arena_of(main, "Child", 1));
    assert_ne!(a, b);
    for d in [a, b] {
        assert!(stmts.iter().any(|s| matches!(&s.kind, bork::mir::StmtKind::ArenaCreateDynamic { dst, .. } if *dst == d)), "{d:?}");
    }
    assert_clean(&source);
}

// --- #530: what an adaptive `Ref` may target (RFC 0008 §17.1) ---

const UNRELATED: &str = include_str!("../programs/build/adaptive_refs/unrelated_scoped_arena.bork");
const UNRELATED_VALUES: &str = include_str!("../programs/build/adaptive_refs/unrelated_scoped_arena_values.bork");

/// Every function of the two fixtures holds an object in a scoped arena that no `Ref<Node>` can point at.
#[test]
fn a_ref_read_from_a_field_or_a_container_does_not_target_an_unrelated_scoped_arena() {
    for source in [UNRELATED, UNRELATED_VALUES] {
        let (_, bodies) = bodies_with(source, |_| {});
        let scoped = bodies.iter().filter(|b| b.blocks.iter().flat_map(|k| &k.stmts).any(|s| matches!(s.kind, bork::mir::StmtKind::ArenaCreateDynamic { scoped: true, .. }))).count();
        assert!(scoped >= 8, "only {scoped} functions have a scoped arena, so the fixture proves nothing");
        assert_clean(source);
    }
    // A handle loaded from a raw buffer has no tracked target at all; it waits as an argument while the block with the scoped arena runs.
    let buffer = "class N { id: i32 }\nclass O { id: i32 }\nfun plus(r: Ref<N>, n: i32): i32 { return n }\n\
unsafe fun f(b: &Buf<Ref<N>>, c: bool): i32 {\n    return plus(slotLoad(&b, 0), if (c) {\n        val o: ArenaRef<O> = O(1)\n        if val x = o { x.id } else { 0 }\n    } else { 0 })\n}\n\
class H {\n    n: i32\n    unsafe fun fresh(): Buf<Ref<N>> { return bufAlloc::<Ref<N>>(arenaOf(this), 1) }\n}\n\
fun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val b = h.fresh()\n        return f(&b, true)\n    }\n}\n";
    assert!(gate_fixtures::body_names(buffer).iter().any(|n| n == "f"));
    assert_clean(buffer);
}

/// Makes the arena `main` allocates its first `class` in a scoped one, as if the planner had not published it.
fn scope_class(class: &'static str) -> impl Fn(&mut bork::mir::Body) {
    move |b| {
        if b.name != "main" {
            return;
        }
        let arena = arena_of(b, class, 0);
        for s in b.blocks.iter_mut().flat_map(|k| k.stmts.iter_mut()) {
            if let bork::mir::StmtKind::ArenaCreateDynamic { dst, parent, scoped } = &mut s.kind {
                if *dst == arena {
                    (*parent, *scoped) = (bork::mir::ArenaTarget::Current, true);
                }
            }
        }
    }
}

/// `main` keeps a `K` outside the block that makes an `N`; `functions` turn something that reaches the `N` into a `Ref<N>`, which
/// `body` gets as `r` and the last line stores into the `K`.
fn adapting(functions: &str, body: &str) -> String {
    format!(
        "class N {{ id: i32 }}\nclass H {{\n    link: ArenaRef<N>\n    strong: Ref<N>\n}}\nclass K {{ peer: Ref<N> }}\n{functions}\n\
fun main(): i32 {{\n    val k: Ref<K> = K(None)\n    if (true) {{\n{body}\n        if val kk = k {{ kk.peer = move r }}\n    }}\n    return 0\n}}\n"
    )
}

/// The type `Ref<N>` alone proves nothing: a callee converts what it reaches, and only its caller knows whose arena that is. Each of
/// these is accepted as the planner places it, and refused at the store in `main` once `N` is scoped in the inner block.
#[test]
fn a_ref_made_by_a_callee_out_of_an_arena_of_its_caller_is_still_refused() {
    let linked = "        val n: ArenaRef<N> = N(1)\n        var h = H(n, None)\n";
    let stash = |inner: &str| &*format!("fun id(n: N): N {{ return move n }}\nfun keep(n: N, k: Ref<K>) {{ if val kk = k {{ kk.peer = move n }} }}\nfun stash(n: N, k: Ref<K>) {{\n{inner}\n}}").leak();
    let stashed = "        val n = N(1)\n        stash(move n, k)\n        val r: Ref<N> = if val kk = k { kk.peer } else { None }".to_string();
    let cases = [
        ("a field of a parameter", "fun get(h: &H): Ref<N> { return h.link }", format!("{linked}        val r: Ref<N> = get(&h)")),
        ("a parameter object", "fun make(n: N): Ref<N> { return move n }", "        val n = N(1)\n        val r: Ref<N> = make(move n)".to_string()),
        ("a field the callee wrote", "fun up(h: &rw H) { h.strong = h.link }", format!("{linked}        up(&rw h)\n        val r: Ref<N> = h.strong")),
        // `get` has no scoped arena, so nothing judges the `ArenaRef` it hands on: the conversion in `up` is an effect of `get` too.
        ("through another callee", "fun up(a: ArenaRef<N>): Ref<N> { return a }\nfun get(h: &H): Ref<N> { return up(h.link) }", format!("{linked}        val r: Ref<N> = get(&h)")),
        ("through a recursive callee", "fun get(h: &H, i: i32): Ref<N> {\n    if (i > 0) { return get(&h, i - 1) }\n    return h.link\n}", format!("{linked}        val r: Ref<N> = get(&h, 2)")),
        ("in a closure", "fun get(h: &H): Ref<N> { return h.link }", format!("{linked}        val f = move (h) {{ -> get(&h) }}\n        val r: Ref<N> = f()")),
        ("in a recursive callee of a closure", "fun get(h: &H, i: i32): Ref<N> {\n    if (i > 0) { return get(&h, i - 1) }\n    return h.link\n}", format!("{linked}        val f = move (h) {{ -> get(&h, 2) }}\n        val r: Ref<N> = f()")),
        // `link` is known to be `None` until `set` writes it.
        ("through a field another callee wrote", "fun set(h: &rw H, a: ArenaRef<N>) { h.link = a }\nfun make(a: ArenaRef<N>): Ref<N> {\n    var h = H(None, None)\n    set(&rw h, a)\n    return h.link\n}\nfun get(h: &H): Ref<N> { return make(h.link) }", format!("{linked}        val r: Ref<N> = get(&h)")),
        // The closure writes `a`, whose own facts still say `None` (#533).
        ("through a variable captured by address", "", "        val n: ArenaRef<N> = N(1)\n        var a: ArenaRef<N> = None\n        val f = { -> a = n }\n        f()\n        val s: Ref<K> = K(a)\n        val r: Ref<N> = if val ss = s { ss.peer } else { None }".to_string()),
        // `s` holds what an earlier read found, that it targets no scoped arena of `main`; then the closure writes it.
        ("over a variable captured by address", "fun seed(): H { return H(None, None) }", "        val h = seed()\n        var s: Ref<N> = h.strong\n        val n: ArenaRef<N> = N(1)\n        val f = { -> s = n }\n        f()\n        val r: Ref<N> = move s".to_string()),
        ("over a field that was read before", "fun seed(): H { return H(None, None) }\nfun up(h: &rw H) { h.strong = h.link }", format!("{linked}        val g = seed()\n        h.strong = g.strong\n        up(&rw h)\n        val r: Ref<N> = h.strong")),
        // `id` hands on an object of `main`. For `stash` it is a result that lives where `id` was told to allocate: in its own region.
        ("an object handed on", stash("    val a: Ref<N> = id(move n)\n    if val kk = k { kk.peer = move a }"), stashed.clone()),
        ("an object handed on, through a local", stash("    val m = id(move n)\n    val a: Ref<N> = move m\n    if val kk = k { kk.peer = move a }"), stashed.clone()),
        ("an object handed on, first as an ArenaRef", stash("    val a: ArenaRef<N> = id(move n)\n    if val kk = k { kk.peer = a }"), stashed.clone()),
        ("an object handed on to a callee that adapts", stash("    val m = id(move n)\n    keep(move m, k)"), stashed.clone()),
    ];
    for (what, functions, body) in cases {
        let source = adapting(functions, &body);
        assert_eq!(findings(&source), Vec::<String>::new(), "{what}: the planner's own placement");
        let f = findings_with(&source, scope_class("N"));
        assert!(f.iter().any(|m| m.starts_with("fn main") && m.contains("Conf: Store: counted lease") && m.contains("scoped arena")), "{what}: {f:#?}");
    }
}

/// The closure keeps `c`, which targeted no scoped arena when it was captured, and writes it when it is called: after that it may not leave.
#[test]
fn a_closure_that_wrote_its_environment_is_not_judged_by_what_it_captured() {
    let source = |call: &str| {
        adapting(
            "fun seed(): H { return H(None, None) }\nfun run(f: FnMut(&H) -> i32): i32 { return 0 }",
            &format!("        val g = seed()\n        val n: ArenaRef<N> = N(1)\n        val h = H(n, None)\n        var c: Ref<N> = g.strong\n        var f: FnMut(&H) -> i32 = move (c) {{ hh ->\n            c = hh.link\n            1\n        }}\n{call}        val b = run(move f)\n        val r: Ref<N> = None"),
        )
    };
    let called = source("        val a = f(&h)\n");
    assert_clean(&called);
    assert_eq!(findings_with(&source(""), scope_class("N")), Vec::<String>::new(), "not called yet");
    let f = findings_with(&called, scope_class("N"));
    assert!(f.len() == 1 && f[0].starts_with("fn main") && f[0].contains("Conf: a Ref that may point into scoped arena") && f[0].contains("passed to a call"), "{f:#?}");
}

/// An `ArenaRef` made from such a `Ref` may be written without a new `Ref`, so nothing opens the state. What a closure keeps is judged as unknown then,
/// however the `ArenaRef` came to be there.
#[test]
fn an_arena_ref_a_closure_keeps_is_unknown_even_if_it_was_made_from_a_ref() {
    let functions = "fun seed(): H { return H(None, None) }\nfun run(f: FnMut(&H) -> i32): i32 { return 0 }\nfun narrow(r: Ref<N>): ArenaRef<N> { return r }\n\
fun hold(r: Ref<N>): FnMut(&H) -> i32 {\n    var c: ArenaRef<N> = r\n    return move (c) { hh ->\n        c = hh.link\n        1\n    }\n}\n\
class Task { go: FnMut(&H) -> i32 }\nfun wrap(r: Ref<N>): Task { return Task(hold(r)) }\nfun use(t: &Task): i32 { return 0 }";
    let writes = |what: &str, place: &str| format!("        var f: FnMut(&H) -> i32 = move ({what}) {{ hh ->\n            {place} = hh.link\n            1\n        }}\n        val a = f(&h)\n        val b = run(move f)\n");
    for (what, body) in [
        ("converted here", format!("        var c: ArenaRef<N> = g.strong\n{}", writes("c", "c"))),
        ("converted by a callee", format!("        var c: ArenaRef<N> = narrow(g.strong)\n{}", writes("c", "c"))),
        ("in a field of an object the closure keeps", format!("        val c: ArenaRef<N> = g.strong\n        var w = H(c, None)\n{}", writes("w", "w.link"))),
        ("written by a closure inside the closure", format!("        var c: ArenaRef<N> = g.strong\n{}", "        var f: FnMut(&H) -> i32 = move (c) { hh ->\n            val g = { -> c = hh.link\n                1 }\n            g()\n        }\n        val a = f(&h)\n        val b = run(move f)\n")),
        ("kept by a closure a callee made", "        var f = hold(g.strong)\n        val a = f(&h)\n        val b = run(move f)\n".to_string()),
        ("kept by a closure in an object a callee made", "        var t = wrap(g.strong)\n        val a = t.go(&h)\n        val b = use(&t)\n".to_string()),
    ] {
        let source = adapting(functions, &format!("        val g = seed()\n        val n: ArenaRef<N> = N(1)\n        val h = H(n, None)\n{body}        val r: Ref<N> = None"));
        assert_clean(&source);
        let f = findings_with(&source, scope_class("N"));
        assert!(f.iter().any(|m| m.starts_with("fn main") && m.contains("Conf: a Ref that may point into scoped arena") && m.contains("passed to a call")), "{what}: {f:#?}");
    }
}

/// The same in programs where that is the only closure, so nothing else says that an `ArenaRef` is kept.
#[test]
fn an_arena_ref_in_an_object_beside_or_inside_a_closure_of_a_callee_is_unknown() {
    let functions = "fun seed(): H { return H(None, None) }\n";
    for (what, more, body) in [
        ("in an object the closure keeps", "class Task { go: FnMut(&H) -> i32 }\nfun make(r: Ref<N>): Task {\n    val c: ArenaRef<N> = r\n    var w = H(c, None)\n    return Task(move (w) { hh ->\n        w.link = hh.link\n        1\n    })\n}\nfun use(t: &Task): i32 { return 0 }", "        var t = make(g.strong)\n        val a = t.go(&h)\n        val b = use(&t)\n"),
        ("in an object a closure keeps, made by a callee of the callee", "class Task { go: FnMut(&H) -> i32 }\nfun make(r: Ref<N>): Task { return inner(move r) }\nfun inner(r: Ref<N>): Task {\n    val c: ArenaRef<N> = r\n    var w = H(c, None)\n    return Task(move (w) { hh ->\n        w.link = hh.link\n        1\n    })\n}\nfun use(t: &Task): i32 { return 0 }", "        var t = make(g.strong)\n        val a = t.go(&h)\n        val b = use(&t)\n"),
        ("in an object a closure keeps, made by a closure", "class Task { go: FnMut(&H) -> i32 }\nfun make(m: (Ref<N>) -> Task, r: Ref<N>): Task { return m(r) }\nfun inner(r: Ref<N>): Task {\n    val c: ArenaRef<N> = r\n    var w = H(c, None)\n    return Task(move (w) { hh ->\n        w.link = hh.link\n        1\n    })\n}\nfun use(t: &Task): i32 { return 0 }", "        var t = make({ r -> inner(r) }, g.strong)\n        val a = t.go(&h)\n        val b = use(&t)\n"),
        ("in a vector the closure keeps", "class Task { go: FnMut(&H) -> i32 }\nfun make(r: Ref<N>): Task {\n    val c: ArenaRef<N> = r\n    var v = Vec::<ArenaRef<N>>()\n    v.push(c)\n    return Task(move (v) { hh ->\n        v[0] = hh.link\n        1\n    })\n}\nfun use(t: &Task): i32 { return 0 }", "        var t = make(g.strong)\n        val a = t.go(&h)\n        val b = use(&t)\n"),
        ("beside the closure", "class Both {\n    link: ArenaRef<N>\n    go: () -> i32\n}\nfun make(r: Ref<N>): Both { return Both(r, { -> 1 }) }\nfun use(t: &Both): i32 { return 0 }", "        var t = make(g.strong)\n        t.link = h.link\n        val b = use(&t)\n"),
        ("in an object a callee made, written and then kept by a closure that only reads", "fun make(r: Ref<N>): H { return H(r, None) }\nfun run(f: () -> i32): i32 { return f() }", "        var w = make(g.strong)\n        w.link = h.link\n        val f = move (w) { -> if val x = w.link { x.id } else { 0 } }\n        val b = run(f)\n"),
        ("in an object a callee made, written and then handed on by another callee", "fun make(r: Ref<N>): H { return H(r, None) }\nfun same(w: H): H { return move w }\nfun run(f: () -> i32): i32 { return f() }", "        var w = make(g.strong)\n        w.link = h.link\n        val v = same(move w)\n        val f = move (v) { -> if val x = v.link { x.id } else { 0 } }\n        val b = run(f)\n"),
        ("in an object that a closure only reads and somebody else knows", "class Task { go: () -> i32 }\nclass S { a: ArenaRef<H> }\nfun make(r: Ref<N>, s: ArenaRef<S>): Task {\n    val w = H(r, None)\n    if val y = s { y.a = w }\n    return Task(move (w) { -> if val x = w.link { x.id } else { 0 } })\n}\nfun use(t: &Task): i32 { return 0 }", "        val s: ArenaRef<S> = S(None)\n        val t = make(g.strong, s)\n        if val y = s { if val x = y.a { x.link = h.link } }\n        val b = use(&t)\n"),
        ("read by a callee out of an object that was written, for a closure that only reads", "class Task { go: () -> i32 }\nfun make(r: Ref<N>): H { return H(r, None) }\nfun keep(w: &H): Task {\n    val c: ArenaRef<N> = w.link\n    return Task(move (c) { -> if val x = c { x.id } else { 0 } })\n}\nfun use(t: &Task): i32 { return 0 }", "        var w = make(g.strong)\n        w.link = h.link\n        val t = keep(&w)\n        val b = use(&t)\n"),
    ] {
        let source = adapting(&format!("{functions}{more}"), &format!("        val g = seed()\n        val n: ArenaRef<N> = N(1)\n        val h = H(n, None)\n{body}        val r: Ref<N> = None"));
        assert_clean(&source);
        let f = findings_with(&source, scope_class("N"));
        assert!(f.iter().any(|m| m.starts_with("fn main") && m.contains("Conf: a Ref that may point into scoped arena") && m.contains("passed to a call")), "{what}: {f:#?}");
    }
}

/// A closure that keeps only `Ref`s may be made by a callee, alone or in an object: a `Ref` in it is written only by an operation that opens the state.
#[test]
fn a_closure_a_callee_made_of_a_ref_keeps_what_is_known_about_it() {
    let functions = "fun hold(r: Ref<N>): () -> i32 { return move (r) { -> if val x = r { x.id } else { 0 } } }\nclass Task { go: () -> i32 }\nfun wrap(r: Ref<N>): Task { return Task(hold(r)) }\n\
fun run(f: () -> i32): i32 { return f() }\nfun use(t: &Task): i32 { return t.go() }\n\
// Another closure that keeps an `ArenaRef` says nothing about these.\nfun other(a: ArenaRef<N>): () -> i32 { return move (a) { -> if val x = a { x.id } else { 0 } } }";
    for (what, body) in [("a closure", "        val b = run(hold(g.strong))\n"), ("a closure in a variable", "        val f = hold(g.strong)\n        val b = run(f)\n"), ("a closure in an object", "        val t = wrap(g.strong)\n        val b = use(&t)\n")] {
        let source = adapting(&format!("{functions}\nfun seed(): H {{ return H(None, None) }}"), &format!("        val g = seed()\n        val n: ArenaRef<N> = N(1)\n{body}        val r: Ref<N> = None"));
        assert_clean(&source);
        assert_eq!(findings_with(&source, scope_class("N")), Vec::<String>::new(), "{what}: no `Ref` can point into the arena of `n`");
    }
    // An `Fn` closure only reads what it captured, so an `ArenaRef` in it is the one that was put there: made here, by a callee, and in an object of a callee.
    let functions = "class Task { go: () -> i32 }\nfun run(f: () -> i32): i32 { return f() }\nfun use(t: &Task): i32 { return t.go() }\nfun seed(): H { return H(None, None) }\n\
fun hold(r: Ref<N>): () -> i32 {\n    val c: ArenaRef<N> = r\n    return move (c) { -> if val x = c { x.id } else { 0 } }\n}\nfun wrap(r: Ref<N>): Task { return Task(hold(r)) }";
    for (what, body) in [
        ("made here", "        val c: ArenaRef<N> = g.strong\n        val f = move (c) { -> if val x = c { x.id } else { 0 } }\n        val b = run(f)\n"),
        ("by a callee", "        val b = run(hold(g.strong))\n"),
        ("in an object", "        val t = wrap(g.strong)\n        val b = use(&t)\n"),
    ] {
        let source = adapting(functions, &format!("        val g = seed()\n        val n: ArenaRef<N> = N(1)\n{body}        val r: Ref<N> = None"));
        assert_clean(&source);
        assert_eq!(findings_with(&source, scope_class("N")), Vec::<String>::new(), "read only, {what}");
        // The builder gives a closure an address only if it writes. If it had one here, others could write the variable.
        // Update `env_modes`, `owned_refs`, and replace the `Clone` temporary with its source so the edited MIR stays
        // verifier-valid and exercises `lease::check` directly.
        let by_address = |b: &mut bork::mir::Body| {
            scope_class("N")(b);
            if !b.env_modes.is_empty() {
                b.env_modes.fill(bork::hir::CaptureMode::ByAddress);
            }
            let mut drop_clones = std::collections::HashSet::new();
            let mut clone_srcs = std::collections::HashMap::new();
            for (bi, bl) in b.blocks.iter().enumerate() {
                for (si, s) in bl.stmts.iter().enumerate() {
                    if let bork::mir::StmtKind::Ref(bork::mir::RefOp::Clone { dst, src }) = &s.kind {
                        clone_srcs.insert(dst.local, (bi, si, src.clone()));
                    }
                }
            }
            for s in b.blocks.iter_mut().flat_map(|k| &mut k.stmts) {
                if let bork::mir::StmtKind::Assign(_, bork::mir::Rvalue::Closure { captures, modes, owned_refs, .. }) = &mut s.kind {
                    modes.fill(bork::hir::CaptureMode::ByAddress);
                    for (cap, owned) in captures.iter_mut().zip(owned_refs.iter_mut()) {
                        if *owned {
                            *owned = false;
                            if let Some(p) = cap.place() {
                                if let Some((bi, si, src)) = clone_srcs.get(&p.local) {
                                    *cap = src.clone();
                                    drop_clones.insert((*bi, *si));
                                }
                            }
                        }
                    }
                }
            }
            for (bi, bl) in b.blocks.iter_mut().enumerate() {
                let mut idx = 0usize;
                bl.stmts.retain(|_| {
                    let keep = !drop_clones.contains(&(bi, idx));
                    idx += 1;
                    keep
                });
            }
        };
        assert!(findings_with(&source, by_address).iter().any(|m| m.starts_with("fn main") && m.contains("passed to a call")), "by address, {what}");
    }
    // One that uses up an `FnOnce` held by a field is an `FnOnce` for its callers, but it still only reads what it captured (#551).
    let once = "class J { o: FnOnce() -> i32 }\nfun run(f: FnOnce() -> i32): i32 { return f() }\nfun seed(): H { return H(None, None) }";
    let source = adapting(once, "        val g = seed()\n        val n: ArenaRef<N> = N(1)\n        val j = J({ -> 1 })\n        val c: ArenaRef<N> = g.strong\n        val f = move (c, j) { -> j.o() + (if val x = c { x.id } else { 0 }) }\n        val b = run(move f)\n        val r: Ref<N> = None");
    assert_clean(&source);
    assert_eq!(findings_with(&source, scope_class("N")), Vec::<String>::new(), "read only, beside a call of an `FnOnce` field");
    // The closure converts what it was given, so what it keeps now may be anything.
    let writes = "fun seed(): H { return H(None, None) }\nfun run(f: FnMut(&H) -> i32): i32 { return 0 }\nfun hold(r: Ref<N>): FnMut(&H) -> i32 {\n    var c: Ref<N> = move r\n    return move (c) { hh ->\n        c = hh.link\n        1\n    }\n}";
    let source = adapting(writes, "        val g = seed()\n        val n: ArenaRef<N> = N(1)\n        val h = H(n, None)\n        var f = hold(g.strong)\n        val a = f(&h)\n        val b = run(move f)\n        val r: Ref<N> = None");
    assert_clean(&source);
    let f = findings_with(&source, scope_class("N"));
    assert!(f.iter().any(|m| m.starts_with("fn main") && m.contains("Conf: a Ref that may point into scoped arena") && m.contains("passed to a call")), "{f:#?}");
}

/// The type checker takes `Cell<closure>` for `Cell<() -> i32>`, and so does the comparison of the flows.
#[test]
fn a_closure_type_as_a_type_argument_is_the_function_type_of_its_signature() {
    assert_clean(include_str!("../programs/build/closures/closure_type_argument.bork"));
    assert_clean(include_str!("../programs/build/adaptive_refs/closure_type_argument_flows.bork"));
}

/// One object, two types: `P<closure>` where it is made and `P<() -> i32>` in the callee. What the callee writes reaches the facts of the caller (#539).
#[test]
fn a_callee_that_sees_a_closure_as_a_function_still_changes_the_fields_of_the_object() {
    let functions = |of: &str| format!("class P<T> {{\n    f: T\n    link: ArenaRef<N>\n    strong: Ref<N>\n}}\nfun up(p: &rw P<{of}>) {{ p.strong = p.link }}");
    let body = |value: &str| format!("        val n: ArenaRef<N> = N(1)\n        var p = P({value}, n, None)\n        up(&rw p)\n        val r: Ref<N> = p.strong");
    for (of, value) in [("i32", "7"), ("() -> i32", "{ -> 1 }"), ("FnMut() -> i32", "{ -> 1 }")] {
        let source = adapting(&functions(of), &body(value));
        assert_clean(&source);
        let f = findings_with(&source, scope_class("N"));
        assert!(f.iter().any(|m| m.starts_with("fn main") && m.contains("scoped arena")), "P<{of}>: {f:#?}");
    }
    // The object is inside another one, which the callee sees as a `Wrap<() -> i32>`.
    let wrapped = "class P<T> {\n    f: T\n    link: ArenaRef<N>\n    strong: Ref<N>\n}\nclass Wrap<T> { p: ArenaRef<P<T>> }\nfun up(w: &Wrap<() -> i32>) { if val x = w.p { x.strong = x.link } }";
    let source = adapting(wrapped, "        val n: ArenaRef<N> = N(1)\n        val w = Wrap(P({ -> 1 }, n, None))\n        up(&w)\n        val r: Ref<N> = if val y = w.p { y.strong } else { None }");
    assert_clean(&source);
    let f = findings_with(&source, scope_class("N"));
    assert!(f.iter().any(|m| m.starts_with("fn main") && m.contains("scoped arena")), "{f:#?}");
}

/// Two instances of a class that no flow of the program takes for each other are never one object, also if both are made with a callable of one
/// signature: what a callee writes into the one says nothing about the other.
#[test]
fn a_write_into_an_object_says_nothing_about_one_made_with_another_callable() {
    let source = |[see, of]: [&str; 2], value: &str, [touch, other]: [&str; 2], other_value: &str| format!("class N {{ id: i32 }}\nclass Other {{ id: i32 }}\nclass P<T> {{\n    f: T\n    link: ArenaRef<N>\n}}\n\
fun see{see}(p: &P<{}>): i32 {{ return 0 }}\nfun touch{touch}(q: &rw P<{}>) {{ q.link = None }}\nfun idOf(a: ArenaRef<N>): i32 {{ return if val x = a {{ x.id }} else {{ 0 }} }}\n\
fun go(n: ArenaRef<N>): i32 {{\n    val o: ArenaRef<Other> = Other(1)\n    val p{} = P({value}, n)\n    var q{} = P({other_value}, None)\n    val a = see(&p)\n    touch(&rw q)\n    return a + idOf(p.link)\n}}\n\
fun main(): i32 {{ return go(None) }}\n", if see.is_empty() { of } else { "T" }, if touch.is_empty() { other } else { "T" }, if see.is_empty() { format!(": P<{of}>") } else { String::new() }, if touch.is_empty() { format!(": P<{other}>") } else { String::new() });
    for (of, value, other, other_value) in [
        (["", "i32"], "1", ["", "bool"], "true"),
        (["", "() -> i32"], "{ -> 1 }", ["", "(i32) -> i32"], "{ x -> x }"),
        (["", "() -> i32"], "{ -> 1 }", ["", "() -> bool"], "{ -> true }"),
        (["", "() -> i32"], "{ -> 1 }", ["", "FnMut() -> i32"], "{ -> 2 }"),
        (["", "() -> i32"], "{ -> 1 }", ["", "i32"], "1"),
        (["<T>", ""], "{ -> 1 }", ["<T>", ""], "{ -> 2 }"),
        (["<T>", ""], "{ -> 1 }", ["", "() -> i32"], "{ -> 2 }"),
    ] {
        assert_clean(&source(of, value, other, other_value));
    }
    // Each is taken for a function type here, for one of its own kind: two groups of instances that do not meet either.
    let groups = source(["", "() -> i32"], "{ -> 1 }", ["", "FnMut() -> i32"], "{ -> 2 }").replace("val p: P<() -> i32>", "val p").replace("var q: P<FnMut() -> i32>", "var q");
    assert!(groups.contains("val p = ") && groups.contains("var q = "));
    assert_clean(&groups);
}

/// What a function that calls a closure adapts is known only after every closure body was analysed, also for its callers and through recursion.
#[test]
fn a_function_that_calls_a_closure_adapts_nothing_if_no_closure_does() {
    let source = "class Node {\n    id: i32\n    peer: Ref<Node>\n}\nclass Other { id: i32 }\n\
fun again(g: (i32) -> i32, i: i32): i32 {\n    if (i > 0) { return again(g, i - 1) }\n    return g(1)\n}\n\
fun wrap(g: (i32) -> i32): i32 { return again(g, 2) }\n\
fun f(a: Ref<Node>, t: Ref<Node>): i32 {\n    val o: ArenaRef<Other> = Other(1)\n    val n = wrap({ x -> x + 1 })\n    if val (ar = a, tr = t) { tr.peer = ar.peer }\n    return n\n}\n\
fun main(): i32 { return f(None, None) }\n";
    assert_clean(source);
    // One closure that makes a `Ref` out of what it is given is enough to end that.
    let adapting = source.replace("fun main(): i32 { return f(None, None) }", "fun main(): i32 {\n    val k = { p -> widen(p) }\n    val r: Ref<Node> = k(None)\n    return f(None, None)\n}\nfun widen(p: ArenaRef<Node>): Ref<Node> { return p }");
    assert_rejected(&adapting, "fn f: ");
}

/// A conversion in the body itself: a target it knows to be scoped breaks I5' there; one it cannot name is not an error by itself, but
/// from then on no adaptive target is narrowed.
#[test]
fn a_conversion_into_a_scoped_arena_breaks_i5_and_an_unknown_one_ends_the_narrowing() {
    let create = adapting("", "        val n = N(1)\n        val r: Ref<N> = move n");
    assert_clean(&create);
    assert!(findings_with(&create, scope_class("N")).iter().any(|m| m.contains("I5': Create: an adaptive Ref is made into scoped arena")));
    let rehome = adapting("", "        val n: ArenaRef<N> = N(1)\n        val r: Ref<N> = n");
    assert_clean(&rehome);
    assert!(findings_with(&rehome, scope_class("N")).iter().any(|m| m.contains("I5': Rehome: an adaptive Ref is made into scoped arena")));
    // `h.link` is an `ArenaRef` nobody can place, read out of the parameter: `r` may be anything.
    let source = "class N { id: i32 }\nclass O { id: i32 }\nclass H { link: ArenaRef<N> }\nclass K { peer: Ref<N> }\n\
fun f(h: Ref<H>, k: Ref<K>, j: Ref<K>) {\n    val o: ArenaRef<O> = O(1)\n    var t: Ref<N> = None\n    if val hh = h { t = hh.link }\n    if val (kk = k, jj = j) { kk.peer = jj.peer }\n}\n\
fun main(): i32 {\n    f(None, None, None)\n    return 0\n}\n";
    assert_rejected(source, "fn f: bb8[2]: Conf: Store");
    assert_clean(&source.replace("t = hh.link", "t = None"));
}

/// The state is a may-fact: a conversion nobody can place counts at a join with a path that has none, and at the head of a loop whose
/// end makes it, for a read that comes before it in the text.
#[test]
fn an_unknown_conversion_on_one_path_or_later_in_the_loop_ends_the_narrowing() {
    let program = |body: &str| {
        format!(
            "class N {{ id: i32 }}\nclass O {{ id: i32 }}\nclass H {{ link: ArenaRef<N> }}\nclass K {{ peer: Ref<N> }}\n\
fun f(h: Ref<H>, k: Ref<K>, j: Ref<K>, c: bool) {{\n    val o: ArenaRef<O> = O(1)\n    var t: Ref<N> = None\n    var i = 0\n{body}\n}}\n\
fun main(): i32 {{\n    f(None, None, None, true)\n    return 0\n}}\n"
        )
    };
    let store = "if val (kk = k, jj = j) { kk.peer = jj.peer }";
    let convert = "if val hh = h { t = hh.link }";
    // The conversion has findings of its own (`h.link` is an `ArenaRef` that may point into the arena of `o`); the store adds one.
    for (what, body, narrowed) in [
        ("one arm of a branch", format!("    if (c) {{ {convert} }}\n    {store}"), false),
        ("the end of a loop", format!("    while (i < 2) {{\n        {store}\n        {convert}\n        i = i + 1\n    }}"), false),
        ("straight after it", format!("    {store}\n    {convert}"), true),
    ] {
        let source = program(&body);
        let (both, alone) = (findings(&source), findings(&source.replace(store, "")));
        assert_eq!(both.len(), alone.len() + usize::from(!narrowed), "{what}: {both:#?}\nwithout the store: {alone:#?}");
        assert!(both.iter().all(|m| m.starts_with("fn f") && m.contains("a counted lease into scoped arena")), "{what}: {both:#?}");
        assert_clean(&source.replace("t = hh.link", "t = None"));
    }
}

/// #530 narrows what an adaptive `Ref` targets and nothing else: an `ArenaRef` read from a field may still point into any scoped arena,
/// and the payload behind a narrowed `Ref` is as unprotected as before once its observation is gone.
#[test]
fn an_arena_ref_is_not_narrowed_and_a_narrowed_ref_protects_nothing() {
    let plain = "class N { id: i32 }\nclass O { id: i32 }\nclass K { peer: ArenaRef<N> }\n\
fun f(k: Ref<K>, j: Ref<K>) {\n    val o: ArenaRef<O> = O(1)\n    if val (kk = k, jj = j) { kk.peer = jj.peer }\n}\n\
fun main(): i32 {\n    f(None, None)\n    return 0\n}\n";
    assert_rejected(plain, "Conf: Store: the owner of a counted lease into scoped arena");
    assert_clean(&plain.replace("peer: ArenaRef<N>", "peer: Ref<N>"));
    assert_unprotected_after_release(
        "class Node {\n    id: i32\n    peer: Ref<Node>\n}\nclass Other { id: i32 }\n\
fun peerOf(r: Ref<Node>): Ref<Node> { return if val x = r { x.peer } else { None } }\n\
fun show(n: &Node): i32 { return n.id }\n\
fun main(): i32 {\n    val a: Ref<Node> = Node(1, None)\n    val o: ArenaRef<Other> = Other(1)\n    val y = peerOf(a)\n    return if val n = y { show(&n) } else { 0 }\n}\n",
    );
}

/// The local `name` of `b`.
fn named(b: &bork::mir::Body, name: &str) -> bork::mir::Local {
    bork::mir::Local(b.locals.iter().position(|l| l.name.as_deref() == Some(name)).unwrap_or_else(|| panic!("no local `{name}` in {}", b.name)) as u32)
}

/// Preservation (RFC 0008 §17.1): a handle, or a value that holds one, keeps its type wherever it flows. Each edit changes one type
/// or one operand of a program that is accepted, and the finding names that flow.
#[test]
fn a_value_that_holds_a_reference_does_not_change_its_type_on_the_way() {
    use bork::mir::{Operand, Place, RefOp, Rvalue, StmtKind};
    const SOURCE: &str = "class N { id: i32 }\nclass K { peer: Ref<N> }\nclass Cell<T> { value: T }\n\
fun take(r: Ref<N>, a: ArenaRef<N>): i32 { return 0 }\n\
fun give(a: ArenaRef<N>): Ref<N> { return a }\n\
fun main(): i32 {\n    val n: ArenaRef<N> = N(1)\n    val r: Ref<N> = n\n    val k = K(r)\n    k.peer = n\n    val p = Cell(n)\n    val q = Cell(r)\n    var v = Vec::<ArenaRef<N>>()\n    var u = Vec::<Ref<N>>()\n    v.push(n)\n    u.push(r)\n    val g = give(n)\n    val t = take(r, n)\n    val f = move (r) { -> take(r, None) }\n    return t + f()\n}\n";
    type Edit = Box<dyn Fn(&mut bork::mir::Body)>;
    let in_body = |name: &'static str, edit: fn(&mut bork::mir::Body)| -> Edit { Box::new(move |b| if b.name == name { edit(b) }) };
    // The rehome of `val r: Ref<N> = n`, replaced by what `with` makes of it.
    fn instead_of_rehome(b: &mut bork::mir::Body, with: fn(Place, Operand) -> StmtKind) {
        let s = b.blocks.iter_mut().flat_map(|k| &mut k.stmts).find(|s| matches!(s.kind, StmtKind::Ref(RefOp::Rehome { adaptive: true, .. }))).expect("a conversion");
        let StmtKind::Ref(RefOp::Rehome { dst, value, .. }) = s.kind.clone() else { unreachable!() };
        s.kind = with(dst, value);
    }
    /// The value `main` gives `to` when it declares it, replaced by `from`.
    fn assign_from(b: &mut bork::mir::Body, to: &str, from: &str) {
        let (to, from) = (named(b, to), named(b, from));
        let s = b.blocks.iter_mut().flat_map(|k| &mut k.stmts).find(|s| matches!(&s.kind, StmtKind::Assign(d, _) if d.is_bare() && d.local == to)).expect("it is assigned");
        s.kind = StmtKind::Assign(Place::local(to), Rvalue::Use(Operand::Copy(Place::local(from))));
    }
    let cases: Vec<(&str, &str, Edit)> = vec![
        ("T1: Assign: a value of `ArenaRef<N>` flows into `Ref<N>`", "fn main", in_body("main", |b| instead_of_rehome(b, |d, v| StmtKind::Assign(d, Rvalue::Use(v))))),
        ("T1: Move: a value of `ArenaRef<N>` flows into `Ref<N>`", "fn main", in_body("main", |b| instead_of_rehome(b, |dst, v| StmtKind::Move { dst, src: v.place().unwrap().clone() }))),
        ("T1: Store: a value of `ArenaRef<N>` flows into `Ref<N>`", "fn main", in_body("main", |b| {
            // `k.peer = n` is clone, rehome, store: the store takes the clone.
            let block = b.blocks.iter_mut().find(|k| k.stmts.windows(2).any(|w| converts(w))).expect("a converting store");
            let i = block.stmts.windows(2).rposition(converts).unwrap();
            let StmtKind::Ref(RefOp::Rehome { value: v, .. }) = block.stmts[i].kind.clone() else { unreachable!() };
            let StmtKind::Ref(RefOp::Store { value, .. }) = &mut block.stmts[i + 1].kind else { unreachable!() };
            *value = v;
            block.stmts.remove(i);
        })),
        ("T1: Assign: a value of `Cell<ArenaRef<N>>` flows into `Cell<Ref<N>>`", "fn main", in_body("main", |b| assign_from(b, "q", "p"))),
        ("T1: Assign: a value of `Vec<ArenaRef<N>>` flows into `Vec<Ref<N>>`", "fn main", in_body("main", |b| assign_from(b, "u", "v"))),
        ("T1: call argument: a value of `Ref<N>` flows into `ArenaRef<N>`", "fn main", in_body("take", |b| b.locals[1].ty = b.locals[2].ty)),
        ("T1: call result: a value of `ArenaRef<N>` flows into `Ref<N>`", "fn main", in_body("give", |b| b.locals[0].ty = b.locals[1].ty)),
        ("T1: closure capture: a value of `Ref<N>` flows into `i32`", "fn main", in_body("main$closure0", |b| b.locals[1].ty = b.locals[0].ty)),
        ("T1: closure result: a value of `Ref<N>` flows into `i32`", "fn main", in_body("main$closure0", |b| b.locals[0].ty = b.locals[1].ty)),
    ];
    assert_clean(SOURCE);
    for (needle, function, edit) in cases {
        let f = findings_with(SOURCE, edit);
        assert!(f.iter().any(|m| m.starts_with(function) && m.contains(needle)), "{needle}: {f:#?}");
    }
}

fn converts(w: &[bork::mir::Statement]) -> bool {
    use bork::mir::{RefOp, StmtKind};
    matches!((&w[0].kind, &w[1].kind), (StmtKind::Ref(RefOp::Rehome { adaptive: true, .. }), StmtKind::Ref(RefOp::Store { fresh: false, .. })))
}
