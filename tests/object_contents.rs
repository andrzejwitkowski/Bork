//! #604: the arena of an object keeps what was built into it. The builder roots that content in the holder's arena, and
//! the verifier asks for it on the executable MIR alone, without the plan.

use bork::frontend::check;
use bork::mir::build::build_program;
use bork::mir::plan::{LifetimeDomain, MemoryPlan};
use bork::mir::safepoint::verify_executable_with;
use bork::mir::{AllocKind, ArenaTarget, Body, Local, RetOrigin, StmtKind, Summaries, TermKind};
use bork::ty::TyCtx;

mod common;

const CLASSES: &str = "class N { id: i32 }\nclass Box { n: N }\n";
/// What the verifier says about content that can end before its holder.
const REFUSED: &str = "that holds it";

/// `main` keeps an `ArenaRef` to the `ty` that `mk` makes past the block that made it, and reads `path` through it.
fn kept_past_its_block(classes: &str, mk: &str, ty: &str, path: &str) -> String {
    format!(
        "{classes}{mk}\nfun main(): i32 {{\n var keep: ArenaRef<{ty}> = None\n if (true) {{\n val b = mk(5)\n keep = b\n }}\n return if val x = keep {{ {path} }} else {{ 1 }}\n}}\n"
    )
}

/// #604 itself.
fn repro() -> String {
    kept_past_its_block(CLASSES, "fun mk(k: i32): Box { return Box(N(k)) }", "Box", "x.n.id")
}

fn built(source: &str) -> (Vec<Body>, TyCtx) {
    built_from(source, |_| {})
}

/// As [`built`], from a memory plan that `edit` has changed.
fn built_from(source: &str, edit: impl FnOnce(&mut MemoryPlan)) -> (Vec<Body>, TyCtx) {
    let mut result = check(source);
    assert!(result.is_ok(), "frontend rejected: {:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mut mono = bork::mono::monomorphize(&hir, &mut result.tcx, &report).expect("monomorphizes");
    edit(&mut mono.memory_plan);
    let bodies = build_program(&mono, &result.tcx).expect("builds");
    (bodies, result.tcx)
}

fn findings(bodies: &[Body], tcx: &TyCtx) -> Vec<String> {
    let sums = Summaries::of(bodies, tcx);
    bodies.iter().flat_map(|b| verify_executable_with(b, tcx, &sums).into_iter().map(move |e| format!("{}: {e}", b.name))).collect()
}

fn body<'a>(bodies: &'a mut [Body], name: &str) -> &'a mut Body {
    bodies.iter_mut().find(|b| b.name == name).unwrap_or_else(|| panic!("no body `{name}`"))
}

/// The dynamic arenas of the objects of `class` in `body`, in source order.
fn arenas_of(body: &Body, class: &str) -> Vec<u32> {
    body.blocks
        .iter()
        .flat_map(|k| &k.stmts)
        .filter_map(|s| match &s.kind {
            StmtKind::Alloc { kind: AllocKind::Object { class: c }, arena: ArenaTarget::Fresh(n), .. } if c == class => Some(*n),
            _ => None,
        })
        .collect()
}

/// Where the last object of `class` in `body` is allocated.
fn place_of(body: &Body, class: &str) -> ArenaTarget {
    body.blocks
        .iter()
        .flat_map(|k| &k.stmts)
        .rev()
        .find_map(|s| match &s.kind {
            StmtKind::Alloc { kind: AllocKind::Object { class: c }, arena, .. } if c == class => Some(arena.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no `{class}`"))
}

/// The owner of the strong root of dynamic arena `arena`.
fn root_of(body: &mut Body, arena: u32) -> &mut ArenaTarget {
    body.blocks
        .iter_mut()
        .flat_map(|k| &mut k.stmts)
        .find_map(|s| match &mut s.kind {
            StmtKind::RegisterStrongRoot { owner, arena: a } if a.0 == arena => Some(owner),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no strong root of _{arena}"))
}

/// Where the call of `callee` in `body` is told to allocate its result.
fn result_sink<'a>(body: &'a mut Body, callee: &str) -> &'a mut ArenaTarget {
    body.blocks
        .iter_mut()
        .filter_map(|k| k.term.as_mut())
        .find_map(|t| match &mut t.kind {
            TermKind::Call { callee: c, hidden, .. } if c == callee => hidden.last_mut(),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no call of `{callee}`"))
}

fn claim(bodies: &mut [Body], claim: RetOrigin) {
    for t in bodies.iter_mut().flat_map(|b| &mut b.blocks).filter_map(|k| k.term.as_mut()) {
        if let TermKind::Call { ret_origin, .. } = &mut t.kind {
            *ret_origin = claim;
        }
    }
}

#[test]
fn content_is_rooted_in_the_arena_of_the_object_that_stores_it() {
    let (mut bodies, tcx) = built(&repro());
    let mk = body(&mut bodies, "mk");
    let (content, holder) = (arenas_of(mk, "N")[0], arenas_of(mk, "Box")[0]);
    assert_eq!(*root_of(mk, content), ArenaTarget::Fresh(holder));
    assert_eq!(*root_of(mk, holder), ArenaTarget::ResultSink);
    assert_eq!(findings(&bodies, &tcx), Vec::<String>::new());
}

#[test]
fn content_rooted_beside_its_holder_is_refused_whatever_the_call_claims() {
    let (mut bodies, tcx) = built(&repro());
    let mk = body(&mut bodies, "mk");
    let content = arenas_of(mk, "N")[0];
    *root_of(mk, content) = ArenaTarget::ResultSink;
    claim(&mut bodies, RetOrigin::Unknown);
    let unknown = findings(&bodies, &tcx);
    assert!(unknown.iter().any(|m| m.starts_with("mk: ") && m.contains(REFUSED)), "{unknown:?}");
    claim(&mut bodies, RetOrigin::Fresh);
    assert_eq!(findings(&bodies, &tcx), unknown);
}

/// The holder need not own the root itself, and no two objects need share an arena.
#[test]
fn a_chain_of_roots_that_leads_to_the_holder_keeps_the_content() {
    let classes = "class N { id: i32 }\nclass Two {\n a: N\n b: N\n}\n";
    let source = kept_past_its_block(classes, "fun mk(k: i32): Two { return Two(N(k), N(k)) }", "Two", "x.a.id");
    let (mut bodies, tcx) = built(&source);
    let mk = body(&mut bodies, "mk");
    let (first, second) = (arenas_of(mk, "N")[0], arenas_of(mk, "N")[1]);
    *root_of(mk, second) = ArenaTarget::Fresh(first);
    assert_eq!(findings(&bodies, &tcx), Vec::<String>::new());
    // The chain has to reach the holder: through a link that does not, both are refused.
    *root_of(body(&mut bodies, "mk"), first) = ArenaTarget::ResultSink;
    let found = findings(&bodies, &tcx);
    assert_eq!(found.iter().filter(|m| m.contains(REFUSED)).count(), 2, "{found:?}");
}

/// `b.n = N(5)` in an inner block. The arena of the new content is made scoped to the block again, as the plan has it.
#[test]
fn scoped_content_in_an_object_that_outlives_its_scope_is_refused() {
    for counted in ["", " val h: ArenaRef<Box> = b\n"] {
        let source = format!("{CLASSES}fun main(): i32 {{\n val b = Box(N(1))\n{counted} if (true) {{\n  b.n = N(5)\n  val q: ArenaRef<N> = b.n\n }}\n return b.n.id\n}}\n");
        let (mut bodies, tcx) = built(&source);
        assert_eq!(findings(&bodies, &tcx), Vec::<String>::new(), "{source}");
        let main = body(&mut bodies, "main");
        let content = *arenas_of(main, "N").last().expect("the new content has an arena of its own");
        for s in main.blocks.iter_mut().flat_map(|k| &mut k.stmts) {
            match &mut s.kind {
                StmtKind::ArenaCreateDynamic { dst: Local(n), parent, scoped } if *n == content => (*parent, *scoped) = (ArenaTarget::Current, true),
                _ => {}
            }
        }
        *root_of(main, content) = ArenaTarget::Current;
        let found = findings(&bodies, &tcx);
        assert!(found.iter().any(|m| m.contains(REFUSED)), "{source}: {found:?}");
    }
}

/// An object made after what it holds, used where both live: no root can go from the older arena to the newer one.
#[test]
fn older_content_is_not_asked_for_a_root() {
    let (mut bodies, tcx) = built(include_str!("../programs/build/arena_refs/holder_of_older_content.bork"));
    claim(&mut bodies, RetOrigin::Unknown);
    assert_eq!(findings(&bodies, &tcx), Vec::<String>::new());
}

/// A limit, not a proof. #575 (contracts of call results) has to turn this into a refusal: nothing here says which arena
/// a call built its result in, so the same facts describe this wrong plan and the valid `val n = mkn(k); return Box(n)`.
#[test]
fn a_call_result_in_the_wrong_arena_is_not_seen_yet() {
    let source = kept_past_its_block(CLASSES, "fun mkn(k: i32): N { return N(k) }\nfun mk(k: i32): Box { return Box(mkn(k)) }", "Box", "x.n.id");
    let (mut bodies, tcx) = built(&source);
    *result_sink(body(&mut bodies, "mk"), "mkn") = ArenaTarget::ResultSink;
    assert_eq!(findings(&bodies, &tcx), Vec::<String>::new());
}

/// #604 (#533, PR 2): each branch of a conditional value is judged on its own, so a wrong arena on any path is refused.
#[test]
fn content_chosen_by_a_branch_in_the_wrong_arena_is_not_seen_yet() {
    let source = kept_past_its_block(CLASSES, "fun mk(k: i32): Box { return Box(if (k > 3) { N(k) } else { N(0) }) }", "Box", "x.n.id");
    let (clean, tcx) = built(&source);
    assert_eq!(findings(&clean, &tcx), Vec::<String>::new(), "unedited");
    for pick in [None, Some(0), Some(1)] {
        let (mut bodies, tcx) = built(&source);
        let mk = body(&mut bodies, "mk");
        let arenas = arenas_of(mk, "N");
        assert_eq!(arenas.len(), 2, "{arenas:?}");
        for content in pick.map_or_else(|| arenas.clone(), |i| vec![arenas[i]]) {
            *root_of(mk, content) = ArenaTarget::ResultSink;
        }
        let found = findings(&bodies, &tcx);
        assert!(found.iter().any(|m| m.starts_with("mk: ") && m.contains(REFUSED)), "pick={pick:?}: {found:?}");
    }
}

/// A limit, not a proof. #574 (the relation of an object to its contents) has to turn this into a refusal: a holder in a region
/// or in a caller's arena is not ordered with a free arena of the content here.
#[test]
fn free_content_under_a_holder_in_no_free_arena_is_not_judged_yet() {
    let local = format!("{CLASSES}fun main(): i32 {{\n val b = Box(N(1))\n if (true) {{\n  b.n = N(5)\n  val q: ArenaRef<N> = b.n\n }}\n return b.n.id\n}}\n");
    let param = format!("{CLASSES}fun fill(h: Box, k: i32): Box {{\n h.n = N(k)\n return Box(N(0))\n}}\nfun main(): i32 {{\n val h = Box(N(2))\n val r = fill(h, 5)\n val q: ArenaRef<N> = h.n\n val z: ArenaRef<Box> = r\n return h.n.id\n}}\n");
    for (source, name, wrong) in [(local, "main", ArenaTarget::Current), (param, "fill", ArenaTarget::ResultSink)] {
        let (mut bodies, tcx) = built(&source);
        let f = body(&mut bodies, name);
        let content = *arenas_of(f, "N").first().expect("an arena of its own");
        let content = if name == "main" { *arenas_of(f, "N").last().unwrap() } else { content };
        assert!(matches!(root_of(f, content), ArenaTarget::ObjectArena(_)), "{source}");
        *root_of(f, content) = wrong;
        assert_eq!(findings(&bodies, &tcx), Vec::<String>::new(), "{source}");
    }
}

/// What is only read while an object is built is not stored by it, so it keeps its own, shorter life.
#[test]
fn a_value_that_is_only_read_keeps_its_own_sink() {
    let source = "class N { id: i32 }\nclass Box { n: N }\nclass Two {\n v: i32\n n: N\n}\n\
        fun mkb(k: i32): Box { return Box(N(k)) }\n\
        fun beside(k: i32): Two { return Two(mkb(k).n.id, N(k)) }\n\
        fun within(k: i32): N { return N(mkb(k).n.id) }\n\
        fun in_condition(k: i32): Box { return Box(if (mkb(k).n.id > 3) { N(k) } else { N(0) }) }\n\
        fun stored(k: i32): Box { return Box(mkb(k).n) }\n\
        fun main(): i32 {\n\
        val a = beside(1)\n val ra: ArenaRef<Two> = a\n val b = within(1)\n val rb: ArenaRef<N> = b\n\
        val c = in_condition(1)\n val rc: ArenaRef<Box> = c\n val d = stored(1)\n val rd: ArenaRef<Box> = d\n return 0\n }\n";
    let (mut bodies, tcx) = built(source);
    // Every holder here has a dynamic arena of its own, so a result made for it would show at the call.
    for (only_read, holder) in [("beside", "Two"), ("within", "N"), ("in_condition", "Box")] {
        let f = body(&mut bodies, only_read);
        assert!(!arenas_of(f, holder).is_empty(), "{only_read}");
        assert_eq!(*result_sink(f, "mkb"), ArenaTarget::ResultSink, "{only_read}");
    }
    let stored = body(&mut bodies, "stored");
    let holder = arenas_of(stored, "Box")[0];
    assert_eq!(*result_sink(stored, "mkb"), ArenaTarget::Fresh(holder), "its content is stored by the handle");
    assert_eq!(findings(&bodies, &tcx), Vec::<String>::new());
}

/// A `Ref`, an array or a `Vec` field is given a lease or a copy of its own, so what it is read from keeps its own sink.
#[test]
fn a_field_that_takes_no_object_by_its_handle_holds_nothing() {
    for (ty, make) in [
        ("ArenaRef<N>", "val n = N(k)\n val r: ArenaRef<N> = n\n return H(r)"),
        ("[i32; 2]", "return H([k, k])"),
        ("Vec<i32>", "var v = Vec::<i32>()\n v.push(k)\n return H(move v)"),
        ("String", "return H(concat(\"ab\", \"cd\"))"),
    ] {
        let source = format!("class N {{ id: i32 }}\nclass H {{ f: {ty} }}\nfun mks(k: i32): H {{\n {make}\n}}\nfun put(h: H, k: i32): N {{\n h.f = mks(k).f\n return N(0)\n}}\nfun main(): i32 {{\n val h = mks(0)\n return put(h, 1).id\n}}\n");
        let (mut bodies, tcx) = built(&source);
        assert_eq!(*result_sink(body(&mut bodies, "put"), "mks"), ArenaTarget::ResultSink, "{ty}");
        assert_eq!(findings(&bodies, &tcx), Vec::<String>::new(), "{ty}");
    }
}

/// The planner reads a build that never chooses a holder's arena: a callee whose result nobody observes gets no dynamic arena.
#[test]
fn the_choice_of_a_holder_does_not_feed_the_planner() {
    let source = "class N { id: i32 }\nclass Box { n: N }\nfun mkn(k: i32): N { return N(k) }\nfun mk(k: i32): Box {\n var b = Box(N(1))\n b.n = mkn(k)\n return b\n}\nfun main(): i32 { return mk(5).n.id }\n";
    let (mut bodies, _) = built(source);
    assert!(!body(&mut bodies, "mkn").blocks.iter().flat_map(|k| &k.stmts).any(|s| matches!(s.kind, StmtKind::ArenaCreateDynamic { .. })));
}

const OLDER: &str = "class N { id: i32 }\nclass Box { n: N }\nclass Mid { n: N }\nclass Deep { m: Mid }\nclass Two {\n a: N\n b: N\n}\n";

/// `main` keeps an `ArenaRef<ty>` to the `b` that `body` makes past its block.
fn kept(functions: &str, ty: &str, body: &str) -> String {
    format!("{OLDER}{functions}\nfun main(): i32 {{\n var keep: ArenaRef<{ty}> = None\n if (true) {{\n  {body}\n  keep = b\n }}\n return 0\n}}\n")
}

#[test]
fn a_holder_of_content_built_before_it_is_built_in_that_contents_arena() {
    for (source, function, holder) in [
        (kept("fun mk(k: i32): Box { val n = N(k)\n return Box(n) }", "Box", "val b = mk(5)"), "mk", "Box"),
        (kept("", "Box", "val n = N(5)\n val b = Box(n)"), "main", "Box"),
        (kept("", "Box", "val n = N(5)\n val m = n\n val b = Box(m)"), "main", "Box"),
        (kept("", "Deep", "val n = N(5)\n val b = Deep(Mid(n))"), "main", "Deep"),
        (kept("", "Two", "val n = N(5)\n val b = Two(n, n)"), "main", "Two"),
        // A `Vec` field takes a copy, so its name is not one of the contents.
        (kept("class Has {\n n: N\n v: Vec<i32>\n}", "Has", "val v = Vec::<i32>()\n val n = N(5)\n val b = Has(n, move v)"), "main", "Has"),
        // Only the named content is covered: a new object beside it is built for the holder, wherever that is.
        (kept("fun mkn(k: i32): N { return N(k) }", "Two", "val n = N(5)\n val b = Two(n, mkn(1))"), "main", "Two"),
    ] {
        let (mut bodies, tcx) = built(&source);
        let body = body(&mut bodies, function);
        assert!(matches!(place_of(body, holder), ArenaTarget::ObjectArena(_)), "{source}");
        assert!(matches!(place_of(body, "N"), ArenaTarget::Fresh(_)), "the content has a dynamic arena: {source}");
        assert_eq!(findings(&bodies, &tcx), Vec::<String>::new(), "{source}");
    }
}

/// What the builder cannot know the arena of, and what nothing outlives, stays as it was.
#[test]
fn a_holder_stays_in_its_own_arena_when_that_of_its_content_is_not_known() {
    for (source, function, holder) in [
        (kept("fun wrap(n: N): Box { return Box(n) }", "Box", "val n = N(5)\n val b = wrap(n)"), "wrap", "Box"),
        (kept("fun mkn(k: i32): N { return N(k) }", "Box", "val n = mkn(5)\n val b = Box(n)"), "main", "Box"),
        (kept("", "Box", "val o = Box(N(5))\n val n = o.n\n val b = Box(n)"), "main", "Box"),
        (kept("", "Two", "val n = N(5)\n val m = N(5)\n val b = Two(n, m)"), "main", "Two"),
        // What lies between the content and the holder in the age order: an arena, a scoped one, a call, a loop.
        (kept("", "Box", "val n = N(5)\n val m = N(1)\n var seen: ArenaRef<N> = None\n seen = m\n val b = Box(n)"), "main", "Box"),
        (kept("", "Box", "val n = N(5)\n val t = N(1)\n val q: ArenaRef<N> = t\n val b = Box(n)"), "main", "Box"),
        (kept("fun nothing(): i32 { return 0 }", "Box", "val n = N(5)\n val z = nothing()\n val b = Box(n)"), "main", "Box"),
        (kept("", "Box", "val n = N(5)\n var i = 0\n while (i < 1) {\n i = i + 1\n }\n val b = Box(n)"), "main", "Box"),
        (kept("", "Box", "val n = N(5)\n for (i in 0..1) {\n }\n val b = Box(n)"), "main", "Box"),
    ] {
        let (mut bodies, _) = built(&source);
        assert!(!matches!(place_of(body(&mut bodies, function), holder), ArenaTarget::ObjectArena(_)), "{source}");
    }
}

/// The content here has a lasting arena, kept by a reference of an outer block, so only the holder decides.
#[test]
fn a_holder_that_needs_no_older_arena_does_not_move_beside_lasting_content() {
    for (class, holder, construct) in [
        // It lives in its block, so it ends before the content does.
        ("", "Box", "val b = Box(n)\n  val r: ArenaRef<Box> = b"),
        // A nullable field takes a copy of the `Option`, which roots what is in it by itself.
        ("class May { n: N? }\n", "May", "val b = May(Some(n))\n  keep = b"),
    ] {
        let source = format!("{OLDER}{class}fun main(): i32 {{\n var seen: ArenaRef<N> = None\n var keep: ArenaRef<{holder}> = None\n if (true) {{\n  val n = N(5)\n  seen = n\n  {construct}\n }}\n return 0\n}}\n");
        let (mut bodies, tcx) = built(&source);
        let main = body(&mut bodies, "main");
        assert!(matches!(place_of(main, "N"), ArenaTarget::Fresh(_)), "{source}");
        assert!(!matches!(place_of(main, holder), ArenaTarget::ObjectArena(_)), "{source}");
        assert_eq!(findings(&bodies, &tcx), Vec::<String>::new(), "{source}");
    }
}

/// The builder does not take it that the plan made the content live long: content in a scoped arena draws no holder.
#[test]
fn content_the_plan_keeps_in_its_block_draws_no_holder() {
    let source = kept("", "Box", "val n = N(5)\n val b = Box(n)");
    let (mut bodies, _) = built_from(&source, |plan| {
        for a in plan.allocations.iter_mut().filter(|a| a.class_name == "N") {
            a.lifetime_domain = LifetimeDomain::LexicalScope(0);
        }
    });
    assert!(!matches!(place_of(body(&mut bodies, "main"), "Box"), ArenaTarget::ObjectArena(_)));
}

/// The planner keeps alive only what this body allocates and names: not an object a callee made.
#[test]
fn a_result_stored_under_a_name_is_not_made_longer_lived() {
    let source = kept("fun mkn(k: i32): N { return N(k) }", "Box", "val n = mkn(5)\n val b = Box(n)");
    let (mut bodies, _) = built(&source);
    assert!(!body(&mut bodies, "mkn").blocks.iter().flat_map(|k| &k.stmts).any(|s| matches!(s.kind, StmtKind::ArenaCreateDynamic { .. })));
}

#[cfg(feature = "codegen")]
mod executables {
    use super::common::{run_all_modes, run_all_modes_printing, run_with_timeout, unique_scratch_dir};
    use std::process::Command;
    use std::time::Duration;

    #[test]
    fn holders_keep_their_contents_under_every_collector() {
        // A reference that expires differently gives another value and still exits 0, so the values are compared too.
        for (name, source) in [
            ("holder_keeps_a_result", include_str!("../programs/build/arena_refs/holder_keeps_a_result.bork")),
            ("holder_keeps_what_is_stored_later", include_str!("../programs/build/arena_refs/holder_keeps_what_is_stored_later.bork")),
            ("holder_of_older_content", include_str!("../programs/build/arena_refs/holder_of_older_content.bork")),
            ("holder_outlives_older_content", include_str!("../programs/build/arena_refs/holder_outlives_older_content.bork")),
            ("holder_of_content_from_elsewhere", include_str!("../programs/build/arena_refs/holder_of_content_from_elsewhere.bork")),
        ] {
            let expected = source.lines().find_map(|l| l.strip_prefix("// stdout: ")).expect("a stdout directive").replace("\\n", "\n");
            run_all_modes_printing(name, source, 0, Some(&expected));
        }
    }

    /// `peak_live_bytes` of a release build of `source`, which exits 0.
    fn peak_live_bytes(source: &str) -> u64 {
        let dir = unique_scratch_dir("object_contents");
        let (input, bin) = (dir.join("main.bork"), dir.join("prog"));
        std::fs::write(&input, source).unwrap();
        let built = run_with_timeout(Command::new(env!("CARGO_BIN_EXE_bork")).args(["build", "-o"]).arg(&bin).arg(&input), Duration::from_secs(120)).unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        let run = run_with_timeout(Command::new(&bin).env("BORK_ARENA_STATS", "1"), Duration::from_secs(60)).unwrap();
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.code(), Some(0), "{stderr}");
        let peak = stderr.split_whitespace().find_map(|w| w.strip_prefix("peak_live_bytes=")).expect("arena stats").parse().unwrap();
        let _ = std::fs::remove_dir_all(dir);
        peak
    }

    /// Placement policy, not a contract of the language: two holders of one `val` share its arena, and the counters belong
    /// to the arena (docs/memory-model.md), so a reference to the first also counts the reference to the second. The leases
    /// stay exact.
    #[test]
    fn holders_of_one_object_share_its_counters() {
        let source = "class N { id: i32 }\nclass Box { n: N }\nfun main(): i32 {\n var keep: ArenaRef<Box> = None\n var other: ArenaRef<Box> = None\n if (true) {\n  val n = N(5)\n  val a = Box(n)\n  val b = Box(n)\n  keep = a\n  println(strongCount(keep))\n  other = b\n  println(strongCount(keep))\n }\n return 0\n}\n";
        run_all_modes_printing("holders_share_counters", source, 0, Some("2\n3\n"));
    }

    /// A limit of the arena model, not a cost the language asks for: an object replaced in a field stays until its holder
    /// ends, because the holder's root on its arena is never released. Only the current content has to stay. To be judged
    /// again with the arena topology work after RFC 0009.
    #[test]
    fn replaced_content_stays_until_its_holder_dies() {
        let program = |rounds: u32| {
            format!("class N {{ id: i32 }}\nclass Box {{ n: N }}\nfun main(): i32 {{\n val b = Box(N(0))\n val r: ArenaRef<Box> = b\n var i = 0\n while (i < {rounds}) {{\n  b.n = N(i)\n  val q: ArenaRef<N> = b.n\n  i = i + 1\n }}\n b.n = N(5)\n return if val x = r {{ x.n.id - 5 }} else {{ 1 }}\n}}\n")
        };
        let (ten, hundred) = (peak_live_bytes(&program(10)), peak_live_bytes(&program(100)));
        assert_eq!((ten, hundred), (208, 1648), "the accepted retention, and no more; less is good news for docs/memory-model.md");
    }

    /// What a field takes out of a temporary object keeps that object too (docs/memory-model.md). A limit of the arena model,
    /// accepted until the topology work, not what the language asks for: the same per write, and gone with the holder.
    #[test]
    fn what_a_field_takes_from_a_temporary_is_bounded_and_released_with_the_holder() {
        for (field, make, accepted) in [
            ("N", "return H(N(k))", (368, 3248)),
            ("Option<ArenaRef<N>>", "val n = N(k)\n val r: ArenaRef<N> = n\n return H(Some(r))", (720, 6480)),
        ] {
            let program = |holders: u32, writes: u32| {
                format!("class N {{ id: i32 }}\nclass H {{ f: {field} }}\nfun mks(k: i32): H {{\n {make}\n}}\nfun put(h: H, k: i32): N {{\n h.f = mks(k).f\n return N(0)\n}}\nfun holder(): i32 {{\n val h = mks(0)\n var i = 0\n while (i < {writes}) {{\n  val z = put(h, i)\n  i = i + 1\n }}\n return 0\n}}\nfun main(): i32 {{\n var j = 0\n while (j < {holders}) {{\n  val q = holder()\n  j = j + 1\n }}\n return 0\n}}\n")
            };
            let (ten, hundred) = (peak_live_bytes(&program(1, 10)), peak_live_bytes(&program(1, 100)));
            assert_eq!((ten, hundred), accepted, "{field}: the accepted retention, and no more; less is good news for docs/memory-model.md");
            assert_eq!(peak_live_bytes(&program(20, 100)), hundred, "{field}: twenty holders one after another hold no more than one");
            run_all_modes("taken_from_a_temporary", &program(20, 100), 0);
        }
    }

    /// A holder built in a loop around an object from before the loop is not moved: every round's arenas lie between. It
    /// retains nothing, and still loses its content where it outlives it (#574). The measurement is kept for #607.
    #[test]
    fn a_holder_in_a_loop_around_older_content_is_not_moved() {
        let program = |owners: u32| {
            format!("class N {{ id: i32 }}\nclass Box {{ n: N }}\nfun get(r: ArenaRef<Box>): i32 {{ return if val x = r {{ x.n.id }} else {{ 1 }} }}\nfun round(): i32 {{\n val n = N(5)\n var i = 0\n while (i < 100) {{\n  val b = Box(n)\n  val r: ArenaRef<Box> = b\n  val q = get(r)\n  i = i + 1\n }}\n return 0\n}}\nfun main(): i32 {{\n var j = 0\n while (j < {owners}) {{\n  val q = round()\n  j = j + 1\n }}\n return 0\n}}\n")
        };
        assert_eq!(peak_live_bytes(&program(1)), 32, "one holder and its content at a time");
        assert_eq!(peak_live_bytes(&program(20)), peak_live_bytes(&program(40)));
        run_all_modes("holders_in_a_loop", &program(20), 0);
    }

    /// The planner gives a named content an arena of its own only where that changes nothing by itself: under a result arena
    /// the content would be rooted there and pile up round after round, also where the holder is not moved (a call lies
    /// between). The peak is that of `main`.
    #[test]
    fn a_holder_that_is_not_moved_does_not_make_its_content_live_longer() {
        let source = "class N { id: i32 }\nclass Box { n: N }\nfun nothing(): i32 { return 0 }\nfun run(): Box {\n var keep: ArenaRef<Box> = None\n var i = 0\n while (i < 100) {\n  val n = N(i)\n  val z = nothing()\n  val b = Box(n)\n  keep = b\n  i = i + 1\n }\n return Box(N(5))\n}\nfun main(): i32 { return run().n.id - 5 }\n";
        assert_eq!(peak_live_bytes(source), 1648);
    }

    /// Temporaries read while an object is built die with their iteration, whatever outlives the object.
    #[test]
    fn a_temporary_that_is_only_read_is_not_retained() {
        let param = |value: &str| {
            format!("class N {{ id: i32 }}\nclass Box {{ n: N }}\nfun mkb(k: i32): Box {{ return Box(N(k)) }}\nfun f(h: Box, k: i32): Box {{\n h.n = N({value})\n return Box(N(0))\n}}\nfun main(): i32 {{\n val h = Box(N(1))\n var i = 0\n while (i < 100) {{\n  val r = f(h, i)\n  i = i + 1\n }}\n return h.n.id - 99\n}}\n")
        };
        let kept = |value: &str| {
            format!("class N {{ id: i32 }}\nclass Box {{ n: N }}\nclass Two {{\n v: i32\n n: N\n}}\nfun mkb(k: i32): Box {{ return Box(N(k)) }}\nfun mk(k: i32): Two {{ return Two({value}, N(k)) }}\nfun main(): i32 {{\n var keep = Vec::<ArenaRef<Two>>()\n var i = 0\n while (i < 100) {{\n  val t = mk(i)\n  keep.push(t)\n  i = i + 1\n }}\n return 0\n}}\n")
        };
        for (with, without) in [(param("mkb(k).n.id"), param("k")), (kept("mkb(k).n.id"), kept("k"))] {
            let (with, without) = (peak_live_bytes(&with), peak_live_bytes(&without));
            // One iteration's temporaries at most, not one per iteration.
            assert!(with <= without + 128, "{with} bytes with a temporary, {without} without");
        }
    }
}

/// #630: the arena of a holder, made early, also takes its closure's environment and what that captured. The bodies as
/// built without that placement, edited by hand, judged by the unchanged verifier and run.
#[cfg(feature = "codegen")]
mod holder_topology {
    use super::common::{run_built_modes, unique_scratch_dir};
    use super::{arenas_of, body};
    use bork::frontend::check;
    use bork::mir::build::build_program;
    use bork::mir::safepoint::verify_program;
    use bork::mir::{AllocKind, ArenaTarget, Body, Rvalue, Statement, StmtKind};
    use bork::mono::Mono;
    use bork::ty::TyCtx;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const MK: &str = "class P { v: i32 }\nclass H { cb: () -> i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n return p.v + q.v }\nfun wrap_r(r: ArenaRef<H>): () -> i32 { return move (r) { -> if val h = r { h.cb() } else { 0 } } }\nfun mk(): () -> i32 {\n val p = P(7)\n val g: () -> i32 = move (p) { -> p.v }\n val r: ArenaRef<H> = H(g)\n return wrap_r(r) }\n";
    const AT_TOP: &str = "fun main(): i32 { val f = mk()\n val z = noise(3)\n println(f())\n return 0 }\n";
    const IN_IF: &str = "fun main(): i32 {\n var f: () -> i32 = { -> 0 }\n if (true) {\n  val tmp = mk()\n  f = move tmp\n }\n val z = noise(3)\n println(f())\n return 0 }\n";

    /// The bodies with `P` and the environment where they were before #630.
    fn without_the_placement(source: &str) -> (Mono, Vec<Body>, TyCtx) {
        let mut result = check(source);
        assert!(result.is_ok(), "frontend rejected: {:?}", result.diagnostics);
        let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
        let mut mono = bork::mono::monomorphize(&hir, &mut result.tcx, &report).expect("monomorphizes");
        mono.memory_plan.together.clear();
        let bodies = build_program(&mono, &result.tcx).expect("builds");
        (mono, bodies, result.tcx)
    }

    /// Makes `H`'s arena before `P` and puts `P`, the environment of `g`, or both into it. Owners do not change.
    fn retarget(mk: &mut Body, p: bool, env: bool) {
        let h = arenas_of(mk, "H")[0];
        let block = mk.blocks.iter_mut().find(|k| k.stmts.iter().any(|s| matches!(s.kind, StmtKind::ArenaCreateDynamic { dst, .. } if dst.0 == h))).expect("H has its arena");
        let at = block.stmts.iter().position(|s| matches!(s.kind, StmtKind::ArenaCreateDynamic { dst, .. } if dst.0 == h)).unwrap();
        let made: Vec<Statement> = block.stmts.drain(at..at + 2).collect();
        assert!(matches!(made[1].kind, StmtKind::RegisterStrongRoot { arena, .. } if arena.0 == h));
        let first = block.stmts.iter().position(|s| matches!(&s.kind, StmtKind::Alloc { kind: AllocKind::Object { class }, .. } if class == "P")).expect("P is allocated");
        block.stmts.splice(first..first, made);
        let (mut objects, mut environments, mut object) = (0, 0, None);
        for s in &mut block.stmts {
            match &mut s.kind {
                StmtKind::Alloc { dst, kind: AllocKind::Object { class }, arena } if class == "P" => {
                    (objects, object) = (objects + 1, Some(dst.local));
                    if p {
                        *arena = ArenaTarget::Fresh(h);
                    }
                }
                StmtKind::Assign(slot, Rvalue::Closure { arena, .. }) => {
                    environments += 1;
                    assert!(slot.is_bare());
                    if env {
                        *arena = ArenaTarget::Fresh(h);
                    }
                }
                // The debug registry names the arena of the object a slot is in.
                StmtKind::Assign(slot, _) if p && Some(slot.local) == object && !slot.is_bare() => {
                    if let Some(owner) = s.debug.as_mut().and_then(|d| d.owner.as_mut()) {
                        *owner = ArenaTarget::Fresh(h);
                    }
                }
                _ => {}
            }
        }
        assert_eq!((objects, environments), (1, 1), "one P and one environment in `mk`");
    }

    /// The executable of `bodies`, through the emitter's own verification.
    fn link(mono: &Mono, tcx: &TyCtx, bodies: &[Body], dir: &Path, source: &str, debug: bool) -> PathBuf {
        let (input, exe) = (dir.join("main.bork"), dir.join(if debug { "debug" } else { "release" }));
        std::fs::write(&input, source).unwrap();
        let context = inkwell::context::Context::create();
        let module = bork::codegen::llvm::emit_module_from(&context, mono, tcx, debug.then_some((source, input.as_path())), bodies.iter().cloned().map(Ok).collect()).expect("emits");
        let object = exe.with_extension("o");
        bork::codegen::llvm::write_object_with_debug(&module, &object, debug, &Default::default()).expect("writes the object");
        let runtime = if debug { env!("BORK_RUNTIME_DEBUG_LIB") } else { env!("BORK_RUNTIME_LIB") };
        let linked = Command::new("clang").arg("-o").arg(&exe).arg(&object).arg(runtime).args(["-lgcc_s", "-lutil", "-lrt", "-lpthread", "-lm", "-ldl"]).output().expect("clang runs");
        assert!(linked.status.success(), "{}", String::from_utf8_lossy(&linked.stderr));
        exe
    }

    #[test]
    fn only_the_whole_topology_passes_the_verifier_and_it_runs() {
        for (name, main) in [("topology_at_top", AT_TOP), ("topology_in_if", IN_IF)] {
            let source = format!("{MK}{main}");
            let (mono, bodies, tcx) = without_the_placement(&source);
            for (p, env) in [(false, false), (false, true), (true, false), (true, true)] {
                let mut edited = bodies.clone();
                if p || env {
                    retarget(body(&mut edited, "mk"), p, env);
                }
                match verify_program(edited.clone(), &tcx) {
                    Ok(_) => assert!(p && env, "{name}: accepted with P {p}, environment {env}"),
                    Err(rejected) => {
                        assert!(!(p && env), "{name}: the target topology is refused: {:?}\n{}", rejected.errors, rejected.dump);
                        assert!(rejected.is_env_lifetime_only(), "{name} (P {p}, environment {env}): {:?}", rejected.errors);
                        continue;
                    }
                }
                let dir = unique_scratch_dir(name);
                let (release, debug) = (link(&mono, &tcx, &edited, &dir, &source, false), link(&mono, &tcx, &edited, &dir, &source, true));
                for (mode, report) in run_built_modes(name, &dir, &release, &debug, 0, Some("7\n")) {
                    assert_eq!(report["hidden_backward_leases"], 0, "{name} ({mode})");
                }
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }
}

/// #630: which programs of `fixtures/holder_placement` get a group, and of what size (holder, environments, objects).
mod holder_groups {
    use bork::frontend::check;
    use std::collections::HashMap;

    const EXPECTED: &[(&str, &[usize])] = &[
        ("p01_r3_arenaref_holder", &[3]),
        ("p02_in_if", &[3]),
        ("p03_literal_in_field", &[3]),
        ("p04_scalar_capture", &[2]),
        ("p05_move_into_holder", &[3]),
        ("p06_aliases", &[3]),
        ("p07_closure_in_closure", &[4]),
        ("p08_two_objects", &[4]),
        ("p09_two_closure_fields", &[5]),
        ("p10_five_objects", &[7]),
        ("p11_holder_with_arenaref", &[3]),
        ("p11_holder_with_concat", &[3]),
        ("p11_holder_with_i32", &[3]),
        ("p11_holder_with_string", &[3]),
        ("p12_handle_in_val", &[3]),
        ("p13_construct_as_argument", &[3]),
        ("p14_two_holders_in_turn", &[3, 3]),
        ("p14_two_holders_interleaved", &[3, 3]),
        ("p15_unrelated_between", &[3]),
        ("p16_call_after_holder", &[3]),
        ("p17_kept_arenaref", &[3]),
        ("p17_kept_ref", &[3]),
        ("p18_used_locally", &[3]),
        ("p19_loop_without_result_sink", &[3]),
        ("p20_beside_604_after", &[3]),
        ("p20_beside_604_before", &[3]),
        ("p21_literal_moving_a_region_object", &[3]),
        ("p22_closure_with_parameter", &[3]),
        ("p23_weak_field_to_an_older_holder", &[3]),
        ("p24_array_length", &[3]),
        ("p24_field_of_a_moved_object", &[3]),
        ("p24_field_of_a_string_holder", &[3]),
        ("p24_field_of_a_temporary", &[3]),
        ("p25_scalar_named_move", &[2]),
        ("p26_scalar_wrapped_literal", &[3]),
        ("p27_in_a_block_without_an_arena", &[3]),
        // Only the holder built first: moving the other would reorder the two arenas.
        ("p28_the_later_members_do_not_reorder_arenas", &[2]),
        ("p29_a_holder_of_604_after_two_groups", &[3, 3]),
        ("p30_promoted_late", &[3]),
        ("p31_constant_closure_field", &[3]),
        ("p32_constant_closure_by_a_name", &[3]),
        ("p33_named_member_and_scalar_literal", &[4]),
        ("p34_while_condition_without_a_result_sink", &[3]),
        ("p35_generic_instances_scalar_read_first", &[3, 4]),
        ("p35_generic_instances_scalar_read_last", &[3, 4]),
        // Only `older`: the other would have to open its arena before that one.
        ("p36_partial_group_around_a_holder_of_604", &[2]),
        ("p37_environment_only_group_read_as_a_value", &[3]),
        ("p38_constant_closure_stored_after_construction", &[3]),
        ("c_w2_call_between", &[]),
        ("c_w2_call_in_an_argument", &[]),
        ("c_w2_calls_in_an_argument_of_the_member", &[]),
        ("c_w2_closure_through_an_if", &[]),
        ("c_w2_holder_in_another_region", &[]),
        ("c_w2_holder_within_a_call", &[]),
        ("c_w2_holder_within_a_construct", &[]),
        ("c_w3_holder_stored_in_a_field", &[]),
        ("c_w3_loop_that_always_returns", &[]),
        ("c_w3_loop_under_a_result_sink", &[]),
        ("c_w3_while_condition_under_a_result_sink", &[]),
        ("c_w4_array", &[]),
        ("c_w4_call_result", &[]),
        ("c_w4_class_with_a_string", &[]),
        ("c_w4_class_with_an_object", &[]),
        ("c_w4_enum", &[]),
        ("c_w4_member_with_its_own_arena", &[]),
        ("c_w4_nullable", &[]),
        ("c_w4_member_promoted_late", &[]),
        ("c_w4_parameter", &[]),
        ("c_w4_reference", &[]),
        ("c_w4_string", &[]),
        ("c_w4_vec", &[]),
        ("c_w5_field_write_names_the_member_arena", &[]),
        ("c_w5_stored_after_construction", &[]),
        ("c_w5_two_consumers_through_an_alias", &[]),
        ("c_w5_var", &[]),
        ("c_w6_arena_between", &[]),
        ("c_w6_arena_in_an_argument", &[]),
        ("c_w6_a_holder_of_604_between_two_holders", &[3]),
        // Only `H(k)`, built first, is grouped: an early arena for `H(g)` would be older than that of `H(k)`.
        ("c_w6_reversed_interleave", &[3]),
        ("c_w7_body_hands_on_the_object", &[]),
        ("c_w7_field_read_as_a_value", &[]),
        ("c_w7_generic_instances_scalar_first", &[]),
        ("c_w7_generic_instances_scalar_last", &[]),
        // The holder of `HG<i32>` keeps its group: the other one is refused before W7 and watches nothing.
        ("c_w7_refused_holder_with_a_call_in_a_member", &[3]),
        ("c_w7_refused_holder_with_its_own_arena_member", &[3]),
        ("c_w7_read_through_another_instance", &[]),
    ];

    fn groups(source: &str) -> Vec<usize> {
        let mut result = check(source);
        assert!(result.is_ok(), "frontend rejected: {:?}", result.diagnostics);
        let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
        let mono = bork::mono::monomorphize(&hir, &mut result.tcx, &report).expect("monomorphizes");
        let mut sizes = HashMap::new();
        for holder in mono.memory_plan.together.values() {
            *sizes.entry(*holder).or_insert(0) += 1;
        }
        let mut sizes: Vec<usize> = sizes.into_values().collect();
        sizes.sort_unstable();
        sizes
    }

    #[test]
    fn the_planner_groups_only_what_the_conditions_allow() {
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/holder_placement");
        let mut listed: Vec<&str> = EXPECTED.iter().map(|(name, _)| *name).collect();
        let mut on_disk: Vec<String> = std::fs::read_dir(&directory).unwrap().map(|f| f.unwrap().path().file_stem().unwrap().to_string_lossy().into_owned()).collect();
        listed.sort_unstable();
        on_disk.sort_unstable();
        assert_eq!(on_disk, listed, "every fixture has an expectation");
        let wrong: Vec<String> = EXPECTED
            .iter()
            .filter_map(|(name, expected)| {
                let got = groups(&std::fs::read_to_string(directory.join(format!("{name}.bork"))).unwrap());
                (got != *expected).then(|| format!("{name}: {got:?}, expected {expected:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}

/// #630: the executable MIR of a group.
mod holder_placement {
    use super::*;
    use bork::mir::Rvalue;

    const DIRECTORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/holder_placement");

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{DIRECTORY}/{name}.bork")).unwrap()
    }

    fn statements<'a>(body: &'a Body) -> impl Iterator<Item = &'a StmtKind> {
        body.blocks.iter().flat_map(|k| &k.stmts).map(|s| &s.kind)
    }

    fn environments(body: &Body) -> Vec<ArenaTarget> {
        statements(body).filter_map(|s| match s { StmtKind::Assign(_, Rvalue::Closure { arena, .. }) => Some(arena.clone()), _ => None }).collect()
    }

    #[test]
    fn the_holder_its_environment_and_what_it_captured_share_one_arena() {
        let (mut bodies, tcx) = built(&fixture("p01_r3_arenaref_holder"));
        assert_eq!(findings(&bodies, &tcx), Vec::<String>::new());
        let mk = body(&mut bodies, "mk");
        let holder = arenas_of(mk, "H")[0];
        assert_eq!(arenas_of(mk, "P"), [holder]);
        assert_eq!(environments(mk), [ArenaTarget::Fresh(holder)]);
        // Of `mk`'s own result, not of the block its caller happens to call it in.
        assert_eq!(*root_of(mk, holder), ArenaTarget::ResultSink);
    }

    /// Only the member itself moves (plan §4): what it is built from keeps its own arena.
    #[test]
    fn what_a_member_is_built_from_stays_where_it_was() {
        let (mut bodies, _) = built(&fixture("p24_field_of_a_temporary"));
        let mk = body(&mut bodies, "mk");
        let holder = arenas_of(mk, "H")[0];
        assert_eq!(arenas_of(mk, "P"), [holder]);
        assert_eq!(place_of(mk, "Q"), ArenaTarget::ResultSink);
    }

    /// Every other argument of the holder is made for its arena, as without the group.
    #[test]
    fn what_else_a_holder_takes_is_made_in_its_arena() {
        let (mut bodies, _) = built(&fixture("p11_holder_with_concat"));
        let mk = body(&mut bodies, "mk");
        let holder = arenas_of(mk, "HF")[0];
        let concat: Vec<_> = statements(mk).filter_map(|s| match s { StmtKind::Intrinsic { arena, .. } => arena.clone(), _ => None }).collect();
        assert_eq!(concat, [ArenaTarget::Fresh(holder)]);
    }

    /// The programs beside #604 run it: its holder is built in the arena of its content, around the groups.
    #[test]
    fn the_programs_beside_604_build_its_holder_beside_its_content() {
        for name in ["p20_beside_604_before", "p20_beside_604_after", "p29_a_holder_of_604_after_two_groups", "p36_partial_group_around_a_holder_of_604"] {
            let (mut bodies, _) = built(&fixture(name));
            let run = body(&mut bodies, "run");
            assert!(matches!(place_of(run, "Box"), ArenaTarget::ObjectArena(_)), "{name}");
        }
    }

    /// Only `older` moves (K1): its arena still opens before that of `h`, which stays where it was.
    #[test]
    fn a_partial_group_keeps_the_order_of_the_arenas() {
        let (mut bodies, tcx) = built(&fixture("p36_partial_group_around_a_holder_of_604"));
        assert_eq!(findings(&bodies, &tcx), Vec::<String>::new());
        let run = body(&mut bodies, "run");
        let [older, h] = arenas_of(run, "HL")[..] else { panic!("two holders") };
        let made: Vec<u32> = statements(run).filter_map(|s| match s { StmtKind::ArenaCreateDynamic { dst, .. } => Some(dst.0), _ => None }).collect();
        let at = |arena: u32| made.iter().position(|&a| a == arena).expect("the arena is made in `run`");
        assert!(at(older) < at(h), "{made:?}");
        // The environment of `older` is in its arena, that of `h` is copied into its arena, as before.
        assert_eq!(environments(run)[1], ArenaTarget::Fresh(older));
    }

    #[test]
    fn a_member_handed_to_its_holder_is_not_copied() {
        for name in ["p05_move_into_holder", "p06_aliases", "p25_scalar_named_move"] {
            let (mut bodies, _) = built(&fixture(name));
            let mk = body(&mut bodies, "mk");
            assert!(!statements(mk).any(|s| matches!(s, StmtKind::CopyInto { .. })), "{name}");
        }
    }

    /// Every program of the matrix, in every mode, with the audit of `-g` clean and no lease backwards.
    #[cfg(feature = "codegen")]
    #[test]
    fn every_program_with_a_group_runs_under_every_collector() {
        use super::common::{parallel_map_sorted, run_all_modes_printing};
        let mut names: Vec<String> = std::fs::read_dir(DIRECTORY)
            .unwrap()
            .map(|f| f.unwrap().path().file_stem().unwrap().to_string_lossy().into_owned())
            .filter(|n| n.starts_with('p'))
            .collect();
        names.sort();
        assert_eq!(names.len(), 48, "{names:?}");
        parallel_map_sorted(&names, 4, |name| {
            let source = fixture(name);
            let expected = source.lines().find_map(|l| l.strip_prefix("// stdout: ")).expect("a stdout directive").replace("\\n", "\n");
            for (mode, report) in run_all_modes_printing(name, &source, 0, Some(&expected)) {
                assert_eq!(report["hidden_backward_leases"], 0, "{name} ({mode})");
            }
        });
    }
}
