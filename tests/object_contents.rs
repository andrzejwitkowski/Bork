//! #604: the arena of an object keeps what was built into it. The builder roots that content in the holder's arena, and
//! the verifier asks for it on the executable MIR alone, without the plan.

use bork::frontend::check;
use bork::mir::build::build_program;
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
    let mut result = check(source);
    assert!(result.is_ok(), "frontend rejected: {:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut result.tcx, &report).expect("monomorphizes");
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

/// A limit, not a proof. #533 (values and arena instances across a join) has to turn this into a refusal.
#[test]
fn content_chosen_by_a_branch_in_the_wrong_arena_is_not_seen_yet() {
    let source = kept_past_its_block(CLASSES, "fun mk(k: i32): Box { return Box(if (k > 3) { N(k) } else { N(0) }) }", "Box", "x.n.id");
    let (mut bodies, tcx) = built(&source);
    let mk = body(&mut bodies, "mk");
    for content in arenas_of(mk, "N") {
        *root_of(mk, content) = ArenaTarget::ResultSink;
    }
    assert_eq!(findings(&bodies, &tcx), Vec::<String>::new());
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

#[cfg(feature = "codegen")]
mod executables {
    use super::common::{run_all_modes, run_with_timeout, unique_scratch_dir};
    use std::process::Command;
    use std::time::Duration;

    #[test]
    fn holders_keep_their_contents_under_every_collector() {
        run_all_modes("holder_keeps_a_result", include_str!("../programs/build/arena_refs/holder_keeps_a_result.bork"), 0);
        run_all_modes("holder_keeps_what_is_stored_later", include_str!("../programs/build/arena_refs/holder_keeps_what_is_stored_later.bork"), 0);
        run_all_modes("holder_of_older_content", include_str!("../programs/build/arena_refs/holder_of_older_content.bork"), 0);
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
