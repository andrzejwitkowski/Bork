//! #591: a reference that leaves an `if`, a `when` or an `if val` as its value. A handle read from a field may hold no lease (`Arena`,
//! RFC 0008 5.2), so it must not outlive the object it was read from: the builder hands out one of its own (`settle`), and the verifier
//! refuses a body in which that is missing or comes too late, on its own evidence.

use std::fs;
use std::path::PathBuf;

use bork::frontend::{check, CheckResult};
use bork::mir::body::*;
use bork::mir::build::{build_program, build_program_for_planner};
use bork::mir::plan::derive_memory_plan;
use bork::mir::safepoint::verify_executable_with;
use bork::mir::Summaries;

#[cfg(feature = "codegen")]
mod common;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/block_values")
}

/// A program for `ArenaRef`, and the same one for `Ref`. (A `Ref<..>` written in it is not under test and stays.)
fn both(src: &str) -> [(&'static str, String); 2] {
    [("arena", src.to_string()), ("ref", src.replace("ArenaRef<", "Ref<"))]
}

/// Every fixture ends with its exit code, in release and with `-g` under every collector, with a clean lease audit.
#[cfg(feature = "codegen")]
#[test]
fn every_fixture_runs_clean_in_all_modes() {
    let mut names: Vec<String> = fs::read_dir(dir()).unwrap().map(|e| e.unwrap().path().file_stem().unwrap().to_string_lossy().into_owned()).collect();
    names.sort();
    // `BLOCK_VALUES=a,b` runs only those (the mutation run of docs/mir/data/591).
    if let Ok(only) = std::env::var("BLOCK_VALUES") {
        names.retain(|n| only.split(',').any(|o| o == n));
    }
    let runs: Vec<(String, String, i32)> = names
        .iter()
        .flat_map(|name| {
            let src = fs::read_to_string(dir().join(format!("{name}.bork"))).unwrap();
            let want = src.lines().next().and_then(|l| l.strip_prefix("// exit: ")).and_then(|x| x.parse().ok()).unwrap_or_else(|| panic!("{name}: no exit directive"));
            both(&src).map(|(kind, src)| (format!("{name}_{kind}"), src, want))
        })
        .collect();
    let failed: Vec<String> = common::parallel_map_sorted(&runs, 2, |(name, src, want)| {
        let e = std::panic::catch_unwind(|| common::run_all_modes(name, src, *want)).err()?;
        let message = e.downcast_ref::<String>().cloned().unwrap_or_default();
        Some(format!("{name}: {}", message.lines().take(2).collect::<Vec<_>>().join(" ")))
    })
    .into_iter()
    .flatten()
    .collect();
    assert!(failed.is_empty(), "{} of {} programs fail:\n{}", failed.len(), runs.len(), failed.join("\n"));
}

/// The transfers out of an `if` or a `when`: rehomes made in a region of one, with the region they name. The arm of an `if val` has its own.
fn transfers(body: &Body) -> Vec<(RegionId, RegionId)> {
    let named = |s: &Statement| if let StmtKind::Ref(RefOp::Rehome { owner: ArenaTarget::Region(to), .. }) = &s.kind { Some((s.region, *to)) } else { None };
    body.blocks.iter().flat_map(|x| &x.stmts).filter_map(named).filter(|(from, _)| is_arm(body, *from)).collect()
}

fn is_arm(body: &Body, r: RegionId) -> bool {
    ["IfThen", "IfElse", "MatchArm"].contains(&format!("{:?}", body.regions[r.0 as usize].site).as_str())
}

/// The fixtures in which a block hands out a handle of its own, how often the MIR does it, and the region the outermost block stands in. In
/// every other one the handle is good as it is (the object is from before the block, a borrow of such a one, a literal), or it is made for the result of the function.
const HANDED_OUT: &[(&str, usize, u32)] = &[
    ("argument", 1, 0),
    ("borrow_of_block_object", 1, 0),
    ("both_arms", 2, 0),
    // The seventh, into a variable, is made for its home.
    ("call_out_of_a_block", 6, 0),
    ("call_out_of_a_block_in_a_loop", 1, 1),
    ("counts_if", 1, 0),
    ("elvis_left", 1, 0),
    ("elvis_right", 1, 0),
    ("field_of_a_temporary", 1, 0),
    ("field_through_two_blocks", 1, 0),
    ("if_field", 1, 0),
    ("if_in_ifval", 1, 0),
    ("in_a_loop", 1, 1),
    ("init_of_the_block", 1, 0),
    ("issue_534", 1, 0),
    ("kept_counts", 4, 0),
    ("kept_from_calls", 13, 0),
    ("kept_from_holders", 8, 0),
    ("kept_in_a_cycle", 1, 0),
    // The block inside the arm of an `if val`.
    ("kept_out_of_an_if_val", 1, 0),
    ("kept_through_three_blocks", 1, 0),
    ("left_side_two_deep", 1, 0),
    // In the home of the variable: the verifier cannot tell who ends that.
    ("literal_for_a_variable", 1, 0),
    ("name_of_the_block", 7, 0),
    // Not the arena of the object the value is stored into.
    ("nested_left_side", 1, 0),
    ("nested_left_side_none", 1, 0),
    ("object_in_a_field", 1, 0),
    ("object_in_a_payload", 1, 0),
    ("object_moved_in", 1, 0),
    // Only where the `Option` is in the block: `inner`, `inner_elvis` and the two `made_*`.
    ("option_payload_blocks", 4, 0),
    // The conversion and `?.` make one themselves.
    ("other_kind", 1, 0),
    ("outer_block_object", 1, 0),
    ("payload_of_an_older_enum_in_the_block", 1, 0),
    ("safe_access", 1, 0),
    ("var_of_the_block", 1, 0),
    ("when_field", 1, 0),
];

fn fixtures() -> Vec<(String, &'static str, String)> {
    let mut names: Vec<PathBuf> = fs::read_dir(dir()).unwrap().map(|e| e.unwrap().path()).collect();
    names.sort();
    let name = |p: &PathBuf| p.file_stem().unwrap().to_string_lossy().into_owned();
    names.iter().flat_map(|p| both(&fs::read_to_string(p).unwrap()).map(|(kind, src)| (name(p), kind, src))).collect()
}

#[test]
fn only_a_handle_that_would_end_with_the_block_is_handed_out_and_only_once() {
    let mut wrong = Vec::new();
    for (name, kind, src) in fixtures() {
        let (res, bodies) = front(&src);
        let sums = Summaries::of(&bodies, &res.tcx);
        let findings: Vec<String> = bodies.iter().flat_map(|b| verify_executable_with(b, &res.tcx, &sums)).map(|e| e.message).collect();
        assert!(findings.is_empty(), "{name} ({kind}): {findings:?}");
        let made: Vec<u32> = bodies.iter().flat_map(transfers).map(|(_, to)| to.0).collect();
        let want = HANDED_OUT.iter().find(|(n, ..)| *n == name).map_or(vec![], |(_, n, to)| vec![*to; *n]);
        if made != want {
            wrong.push(format!("{name} ({kind}): {made:?}, not {want:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `keep` is for the value of a block on its way to a region, and for an `ArenaRef`: not for a result, an object, a conversion or a `Ref`.
#[test]
fn a_handle_is_kept_on_the_way_to_a_region_only() {
    let (mut kept, mut made) = (0, 0);
    // `?.` makes a handle of its own, as it did.
    for (name, kind, src) in fixtures().into_iter().filter(|(name, ..)| name != "safe_access") {
        let (_, bodies) = front(&src);
        for b in &bodies {
            for s in b.blocks.iter().flat_map(|x| &x.stmts) {
                let StmtKind::Ref(RefOp::Rehome { dst, owner, value, adaptive, keep }) = &s.kind else { continue };
                let ty = |p: &Place| b.locals[p.local.0 as usize].ty;
                let one_type = value.place().is_some_and(|p| p.is_bare() && ty(p) == ty(dst));
                assert_eq!(*keep, !adaptive && one_type && matches!(owner, ArenaTarget::Region(_)), "{name} ({kind}): {:?}", s.kind);
                if *keep { kept += 1 } else { made += 1 }
            }
        }
    }
    assert!(kept > 50 && made > 50, "{kept} {made}");
}

/// The transfer is no reason to give an object a longer life: without it the planner decides the same.
#[test]
fn the_memory_plan_does_not_depend_on_the_transfer() {
    for (name, kind, src) in fixtures() {
        let mut res = check(&src);
        let (hir, report) = (res.hir.take().unwrap(), res.report.take().unwrap());
        let mono = bork::mono::monomorphize(&hir, &mut res.tcx, &report).expect("monomorphizes");
        let mut bodies = build_program_for_planner(&mono, &res.tcx).expect("builds");
        let with = derive_memory_plan(&bodies, &res.tcx);
        assert_eq!(mono.memory_plan, with, "{name} ({kind}): the plan the program is built with");
        for b in &mut bodies {
            let before = b.clone();
            without_rehome_if(b, |s| is_arm(&before, s.region));
        }
        assert_eq!(derive_memory_plan(&bodies, &res.tcx), with, "{name} ({kind})");
    }
}

// --- the verifier on edited MIR ---

const HEAD: &str = "class Node { id: i32\n me: ArenaRef<Node> }
fun same(n: Node): Node { return n }
fun mk(): ArenaRef<Node> {
    val o = Node(7, None)
    val h: ArenaRef<Node> = o
    o.me = h
    return h
}
fun idOf(r: ArenaRef<Node>): i32 { return if val x = r { x.id } else { 0 } }
fun main(): i32 {
";

/// Two objects of the block, each in a dynamic arena with a root of its own. The value is read from the second.
const ROOTED: &str = "    val r: ArenaRef<Node> = if (true) {
        val p = Node(1, None)
        val hp: ArenaRef<Node> = p
        val o = Node(7, None)
        val h: ArenaRef<Node> = o
        o.me = h
        o.me
    } else { None }
    return idOf(r)
}
";

/// The value is read from an object that nobody but its observation keeps.
const OBSERVED: &str = "    var m: ArenaRef<Node> = mk()
    val r: ArenaRef<Node> = if val x = m {
        m = None
        x.me
    } else { None }
    return idOf(r)
}
";

/// The same through a variable.
const HELD: &str = "    var m: ArenaRef<Node> = mk()
    val r: ArenaRef<Node> = if val x = m {
        val t: ArenaRef<Node> = x.me
        t
    } else { None }
    return idOf(r)
}
";

const SAFE: &str = "    val m: ArenaRef<Node> = mk()
    val r: ArenaRef<Node> = m?.me
    return idOf(r)
}
";

const LOOP: &str = "    var i = 0
    var r: ArenaRef<Node> = None
    while (i < 3) {
        val o = same(Node(7, None))
        val h: ArenaRef<Node> = o
        o.me = h
        r = o.me
        i = i + 1
    }
    return idOf(r)
}
";

const OBSERVED_IN_LOOP: &str = "    var i = 0
    var m: ArenaRef<Node> = mk()
    var r: ArenaRef<Node> = None
    while (i < 3) {
        if val x = m {
            val t: ArenaRef<Node> = x.me
            r = t
        }
        i = i + 1
    }
    return idOf(r)
}
";

/// The outer `o` is good for the block. `q` is not.
const TWO_OWNERS: &str = "    val o = same(Node(5, None))
    val h: ArenaRef<Node> = o
    o.me = h
    val r: ArenaRef<Node> = if (true) {
        val q = same(Node(7, None))
        val g: ArenaRef<Node> = q
        q.me = g
        o.me
    } else { None }
    return idOf(r)
}
";

fn front(src: &str) -> (CheckResult, Vec<Body>) {
    let mut res = check(src);
    assert!(res.is_ok(), "{:?}", res.diagnostics);
    let (hir, report) = (res.hir.take().unwrap(), res.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut res.tcx, &report).expect("monomorphizes");
    let bodies = build_program(&mono, &res.tcx).expect("builds");
    (res, bodies)
}

/// Findings of the executable verifier on `HEAD + main`, for both reference types, after `edit` changed the MIR of `main`.
fn findings(main: &str, edit: impl Fn(&mut Body)) -> Vec<Vec<String>> {
    findings_in("main", main, edit)
}

fn findings_in(function: &str, main: &str, edit: impl Fn(&mut Body)) -> Vec<Vec<String>> {
    both(&format!("{HEAD}{main}"))
        .iter()
        .map(|(_, src)| {
            let (res, mut bodies) = front(src);
            edit(bodies.iter_mut().find(|b| b.name == function).unwrap());
            let sums = Summaries::of(&bodies, &res.tcx);
            bodies.iter().flat_map(|b| verify_executable_with(b, &res.tcx, &sums)).map(|e| e.message).collect()
        })
        .collect()
}

#[track_caller]
fn accepted(main: &str, edit: impl Fn(&mut Body)) {
    for f in findings(main, edit) {
        assert!(f.is_empty(), "{f:?}");
    }
}

#[track_caller]
fn refused(main: &str, edit: impl Fn(&mut Body), needle: &str) {
    for f in findings(main, edit) {
        assert!(f.iter().any(|m| m.contains(needle)), "no `{needle}` in {f:?}");
    }
}

fn stmts(b: &mut Body) -> impl Iterator<Item = &mut Statement> {
    b.blocks.iter_mut().flat_map(|x| &mut x.stmts)
}

/// The `n`-th dynamic arena the body creates.
fn arena(b: &mut Body, n: usize) -> Local {
    stmts(b).filter_map(|s| if let StmtKind::ArenaCreateDynamic { dst, .. } = &s.kind { Some(*dst) } else { None }).nth(n).expect("a dynamic arena")
}

fn root(b: &mut Body, of: Local, by: ArenaTarget) {
    let mut n = 0;
    for s in stmts(b) {
        if let StmtKind::RegisterStrongRoot { owner, arena } = &mut s.kind {
            if *arena == of {
                (*owner, n) = (by.clone(), n + 1);
            }
        }
    }
    assert_eq!(n, 1, "one root of the arena");
}

#[track_caller]
fn at(b: &Body, pick: impl Fn(&Statement) -> bool) -> (usize, usize) {
    b.blocks.iter().enumerate().find_map(|(i, x)| x.stmts.iter().position(&pick).map(|j| (i, j))).expect("the statement to edit")
}

fn named(b: &Body, name: &str) -> Local {
    Local(b.locals.iter().position(|l| l.name.as_deref() == Some(name)).expect("the variable") as u32)
}

fn is_rehome(s: &Statement) -> bool {
    matches!(&s.kind, StmtKind::Ref(RefOp::Rehome { value: Operand::Move(_), .. }))
}

fn insert(b: &mut Body, (i, j): (usize, usize), kind: StmtKind) {
    let like = b.blocks[i].stmts[j].clone();
    b.blocks[i].stmts.insert(j, Statement { kind, debug: None, ..like });
}

fn without_rehome(b: &mut Body) {
    without_rehome_if(b, |_| true);
}

/// Takes rehomes out: what was made from one is made from its source.
fn without_rehome_if(b: &mut Body, pick: impl Fn(&Statement) -> bool) {
    while let Some((i, j)) = b.blocks.iter().enumerate().find_map(|(i, x)| x.stmts.iter().position(|s| is_rehome(s) && pick(s)).map(|j| (i, j))) {
        let StmtKind::Ref(RefOp::Rehome { dst, value: Operand::Move(from), .. }) = b.blocks[i].stmts.remove(j).kind else { unreachable!() };
        for s in &mut b.blocks[i].stmts[j..] {
            if let StmtKind::Assign(_, Rvalue::Use(Operand::Move(p))) = &mut s.kind {
                if *p == dst {
                    *p = from.clone();
                }
            }
        }
    }
}

fn observation(b: &mut Body) -> Local {
    stmts(b).find_map(|s| if let StmtKind::Observe { obs, .. } = &s.kind { Some(*obs) } else { None }).expect("an observation")
}

const ARENA_ENDS: &str = "whose kind it carries at the end of r1";

#[test]
fn a_root_counts_until_its_last_owner_ends() {
    let own = |b: &mut Body, by| {
        let a = arena(b, 1);
        root(b, a, by);
    };
    accepted(ROOTED, |_| {});
    refused(ROOTED, |b| own(b, ArenaTarget::Current), ARENA_ENDS);
    // Rooted by the other arena, which is rooted outside, or in the block.
    let chained = |b: &mut Body| {
        let first = arena(b, 0);
        own(b, ArenaTarget::Fresh(first.0));
    };
    accepted(ROOTED, chained);
    refused(ROOTED, |b| (chained(b), { let first = arena(b, 0); root(b, first, ArenaTarget::Current) }).1, ARENA_ENDS);
}

#[test]
fn a_new_instance_of_the_arena_does_not_keep_an_object_of_the_one_before() {
    // The object is of the first instance, rooted in the block; the new one is rooted outside.
    let again = |b: &mut Body, pick: &dyn Fn(&Statement) -> bool| {
        let a = arena(b, 1);
        root(b, a, ArenaTarget::Current);
        let here = at(b, pick);
        insert(b, here, StmtKind::RegisterStrongRoot { owner: ArenaTarget::Region(RegionId(0)), arena: a });
        insert(b, here, StmtKind::ArenaCreateDynamic { dst: a, parent: ArenaTarget::Root, scoped: false });
    };
    // Right before the read, or before the object gets its name: nothing is recorded for it yet.
    refused(ROOTED, |b| { let o = named(b, "o"); again(b, &|s| matches!(&s.kind, StmtKind::Ref(RefOp::Clone { src: Operand::Copy(p), .. }) if p.local == o && !p.is_bare())) }, ARENA_ENDS);
    refused(ROOTED, |b| { let o = named(b, "o"); again(b, &|s| matches!(&s.kind, StmtKind::Assign(p, _) if *p == Place::local(o))) }, ARENA_ENDS);
}

#[test]
fn an_object_of_unknown_origin_ends_with_the_block_that_got_it() {
    let block = "    val r: ArenaRef<Node> = if (true) {\n        val o = same(Node(7, None))\n        val h: ArenaRef<Node> = o\n        o.me = h\n        o.me\n    } else { None }\n    return idOf(r)\n}\n";
    refused(block, without_rehome, ARENA_ENDS);
    // The outer variable takes the object of the block, whatever its declaration says.
    accepted(TWO_OWNERS, |_| {});
    refused(
        TWO_OWNERS,
        |b| {
            let (o, q) = (named(b, "o"), named(b, "q"));
            let read = at(b, |s| s.region != RegionId(0) && matches!(&s.kind, StmtKind::Ref(RefOp::Clone { src: Operand::Copy(p), .. }) if p.local == o && !p.is_bare()));
            insert(b, read, StmtKind::Assign(Place::local(o), Rvalue::Use(Operand::Copy(Place::local(q)))));
        },
        ARENA_ENDS,
    );
}

/// An object nothing at all is known about: `o` is there on one path only, so not even its assignment counts.
#[test]
fn the_region_of_the_variable_is_what_is_left() {
    let block = "    val r: ArenaRef<Node> = if (true) {\n        val o = Node(7, None)\n        val h: ArenaRef<Node> = o\n        o.me = h\n        o.me\n    } else { None }\n    return idOf(r)\n}\n";
    accepted(block, |_| {});
    refused(
        block,
        |b| {
            // A buffer operation is no source of an object: whatever it leaves in `o` has no fact.
            let o = named(b, "o");
            let read = at(b, |s| matches!(&s.kind, StmtKind::Ref(RefOp::Clone { src: Operand::Copy(p), .. }) if p.local == o && !p.is_bare()));
            insert(b, read, StmtKind::Promote { dst: Place::local(o), src: Place::local(o), arena: ArenaTarget::Region(RegionId(0)) });
        },
        ARENA_ENDS,
    );
}

#[test]
fn a_handle_does_not_cross_the_reset_of_the_region_its_object_ends_with() {
    accepted(LOOP, |_| {});
    refused(
        LOOP,
        |b| {
            let r = named(b, "r");
            let (i, j) = at(b, |s| s.region != RegionId(0) && matches!(&s.kind, StmtKind::Ref(RefOp::Store { slot, .. }) if *slot == Place::local(r)));
            let store = b.blocks[i].stmts.remove(j);
            let (i, j) = at(b, |s| matches!(s.kind, StmtKind::RegionReset { .. }));
            b.blocks[i].stmts.insert(j + 1, store);
        },
        "whose kind it carries at the reset of r1",
    );
}

#[test]
fn an_observed_object_is_kept_by_its_observation_and_no_longer() {
    accepted(OBSERVED, |_| {});
    refused(OBSERVED, without_rehome, "outlives it at the end of r1");
    let release_first = |b: &mut Body| {
        let obs = observation(b);
        b.blocks.iter_mut().for_each(|x| x.stmts.retain(|s| s.kind != StmtKind::ObservationRelease(obs)));
        let rehome = at(b, is_rehome);
        insert(b, rehome, StmtKind::ObservationRelease(obs));
    };
    refused(OBSERVED, release_first, "and outlives its release");
    accepted(SAFE, |_| {});
    refused(SAFE, without_rehome, "and outlives its release");
    refused(SAFE, release_first, "and outlives its release");
}

/// The read of the variable `t` in the block.
fn read_of_t(b: &Body) -> (usize, usize) {
    let t = named(b, "t");
    at(b, |s| matches!(&s.kind, StmtKind::Ref(RefOp::Clone { src: Operand::Copy(p), .. }) if *p == Place::local(t)))
}

#[test]
fn a_new_observation_in_the_slot_does_not_renew_what_the_old_one_kept() {
    accepted(HELD, |_| {});
    let release = |b: &mut Body| {
        let (obs, read) = (observation(b), read_of_t(b));
        insert(b, read, StmtKind::ObservationRelease(obs));
    };
    refused(HELD, release, "is read after observation");
    // The slot is taken again, by an observation that does hold its pin: `t` is still from the first one, released or not.
    let take_again = |b: &mut Body| {
        let mut again = stmts(b).find(|s| matches!(s.kind, StmtKind::Observe { .. })).unwrap().kind.clone();
        if let StmtKind::Observe { value, .. } = &mut again {
            *value = Operand::Copy(Place::local(named(b, "m")));
        }
        let read = read_of_t(b);
        insert(b, read, again);
    };
    refused(HELD, |b| (release(b), take_again(b)).1, "is read after observation");
    refused(HELD, take_again, "is read after observation");
}

/// `t` is a handle read out of an observed object, `x`. `use_` stands after the place where the observation ends (`ended`).
fn read_under(use_: &str) -> String {
    format!(
        "    var m: ArenaRef<Node> = mk()\n    var q: ArenaRef<Node> = None\n    val k = K(None)\n    val n: i32 = if val x = m {{\n        val t: ArenaRef<Node> = x.me\n\
         {use_}\n        1\n    }} else {{ 0 }}\n    return n + idOf(q) + idOf(k.peer)\n}}\nclass K {{ peer: ArenaRef<Node> }}\n\
         fun look(r: &ArenaRef<Node>): i32 {{ return 1 }}\n"
    )
}

const HERE: &str = "        val here = 41\n";

/// The observation of `x` ends at `HERE`.
fn ended(b: &mut Body) {
    let (obs, here) = (observation(b), named(b, "here"));
    let at = at(b, |s| matches!(&s.kind, StmtKind::Assign(p, _) if *p == Place::local(here)));
    insert(b, at, StmtKind::ObservationRelease(obs));
}

/// The first `Observe` or `IsNone` of a copy of `t` reads `t` itself.
fn directly(b: &mut Body) {
    let t = Place::local(named(b, "t"));
    let (i, j) = at(b, |s| matches!(&s.kind, StmtKind::Ref(RefOp::Clone { src: Operand::Copy(p), .. }) if *p == t));
    let StmtKind::Ref(RefOp::Clone { dst, .. }) = b.blocks[i].stmts[j].kind.clone() else { unreachable!() };
    let observed = match &mut b.blocks[i].stmts[j + 1].kind {
        StmtKind::Observe { value, .. } | StmtKind::Ref(RefOp::IsNone { value, .. }) => std::mem::replace(value, Operand::Copy(t)),
        k => panic!("{k:?}"),
    };
    assert_eq!(observed, Operand::Copy(dst.clone()));
    if matches!(b.blocks[i].stmts[j + 1].kind, StmtKind::Observe { .. }) {
        assert_eq!(b.blocks[i].stmts.remove(j + 2).kind, StmtKind::Ref(RefOp::Drop(Operand::Move(dst))));
        b.blocks[i].stmts.remove(j);
    }
}

const ENDED: &str = "is read after observation";

/// What looks at the target, or reads the object the handle is in.
#[test]
fn an_operation_that_needs_the_target_is_refused_after_the_observation() {
    for (before, after) in [
        // `Observe`, of a copy: directly is below.
        ("", "        val u = if val y = t { y.id } else { 0 }"),
        ("", "        val u: ArenaRef<Node> = t?.me"),
        // `Store` into a variable, into a field and into a new object.
        ("", "        q = t"),
        ("", "        k.peer = t"),
        ("", "        val u = K(t)"),
        ("", "        val u = strongCount(t)"),
        ("", "        val u = weakCount(t)"),
        // The callee may do any of that, a closure as well: it has `t`, also if it was made before.
        ("", "        val u = idOf(t)"),
        ("", "        val f = { -> idOf(t) }\n        val u = f()"),
        ("        val f = { -> idOf(t) }\n", "        val u = f()"),
        ("        val f = { -> idOf(t) }\n        val g = f\n", "        val u = g()"),
        ("", "        val u = look(&t)"),
        ("        val p = &t\n", "        val u = look(&p)"),
        // The slot is in the object: nothing can be read there, not even that it is `None`.
        ("", "        val u: ArenaRef<Node> = x.me"),
        ("", "        val u = x.me == None"),
        ("        val p = &x\n", "        val u: ArenaRef<Node> = p.me"),
    ] {
        let src = read_under(&format!("{before}{HERE}{after}"));
        accepted(&src, |_| {});
        refused(&src, ended, ENDED);
    }
}

/// An array read out of the object is that array, not a new one.
#[test]
fn an_element_of_an_array_of_the_object_needs_the_object() {
    for (before, after) in [
        ("", "        q = x.a[0]"),
        ("        val a = x.a\n", "        q = a[0]"),
        ("        val a = x.a\n", "        val u = a[0] == None"),
        ("        val a = x.a\n        val b = a\n", "        q = b[0]"),
        ("        val a = x.a[0..1]\n", "        q = a[0]"),
    ] {
        let src = format!(
            "    val m: ArenaRef<Hold> = hold()\n    var q: ArenaRef<Node> = None\n    if val x = m {{\n{before}{HERE}{after}\n    }}\n    return idOf(q)\n}}\n\
             class Hold {{ a: [ArenaRef<Node>; 1] }}\nfun hold(): ArenaRef<Hold> {{ return Hold([mk()]) }}\n"
        );
        accepted(&src, |_| {});
        refused(&src, ended, ENDED);
    }
}

/// What takes the bits of the handle and no more: right for a handle whose target is gone, as for an expired weak one (`refs.rs`).
#[test]
fn an_operation_on_the_handle_alone_is_accepted_after_the_observation() {
    for after in [
        "        val u = t == None",
        "        val u: ArenaRef<Node> = t",
        "        val u: ArenaRef<Node> = t ?: None",
        "        val u: ArenaRef<Node> = t\n        val v = u == t",
    ] {
        let src = read_under(&format!("{HERE}{after}"));
        accepted(&src, |_| {});
        accepted(&src, ended);
    }
    // The copy keeps what the handle depended on.
    refused(&read_under(&format!("{HERE}        val u: ArenaRef<Node> = t\n        q = u")), ended, ENDED);
    refused(&read_under(&format!("{HERE}        val u: ArenaRef<Node> = t ?: None\n        q = u")), ended, ENDED);
}

/// No `Clone` in between.
#[test]
fn a_variable_is_observed_directly_only_while_its_observation_lasts() {
    let observe = read_under(&format!("{HERE}        val u = if val y = t {{ y.id }} else {{ 0 }}"));
    accepted(&observe, directly);
    refused(&observe, |b| (directly(b), ended(b)).1, ENDED);
    // The slot is taken again and holds a pin, of another object.
    let again = |b: &mut Body| {
        let mut again = stmts(b).find(|s| matches!(s.kind, StmtKind::Observe { .. })).unwrap().kind.clone();
        if let StmtKind::Observe { value, .. } = &mut again {
            *value = Operand::Copy(Place::local(named(b, "m")));
        }
        directly(b);
        let here = named(b, "here");
        let (i, j) = at(b, |s| matches!(&s.kind, StmtKind::Assign(p, _) if *p == Place::local(here)));
        insert(b, (i, j + 1), again);
    };
    refused(&observe, again, ENDED);
    refused(&observe, |b| (again(b), ended(b)).1, ENDED);
    // `IsNone` asks the handle alone.
    let none = read_under(&format!("{HERE}        val u: ArenaRef<Node> = t ?: None"));
    accepted(&none, directly);
    accepted(&none, |b| (directly(b), ended(b)).1);
}

/// The value is read from an object that is older than the block, but nothing says so. Another block has been there before.
const KEPT: &str = "    return idOf(f(1))
}
fun f(c: i32): ArenaRef<Node> {
    val h = Node(7, None)
    if (c == 0) {
        val beside = Node(1, None)
        beside.id = 2
    }
    val r: ArenaRef<Node> = if (c == 1) {
        val own = Node(3, None)
        own.id = 4
        val o = same(move h)
        o.me
    } else { None }
    return r
}
";

/// What the verifier asks of a `Rehome` with `keep`, whoever wrote it (#591).
#[test]
fn a_kept_handle_goes_to_a_region_around_it_and_changes_nothing_else() {
    let findings = |src: &str, edit: &dyn Fn(&mut CheckResult, &mut Body)| -> Vec<String> {
        let (mut res, mut bodies) = front(src);
        edit(&mut res, bodies.iter_mut().find(|b| b.name == "f").unwrap());
        let sums = Summaries::of(&bodies, &res.tcx);
        bodies.iter().flat_map(|b| verify_executable_with(b, &res.tcx, &sums)).map(|e| e.message).collect()
    };
    let src = format!("{HEAD}{KEPT}");
    let kept = |b: &Body| at(b, |s| matches!(s.kind, StmtKind::Ref(RefOp::Rehome { keep: true, .. })));
    let change = |edit: &dyn Fn(RegionId, &mut RefOp)| {
        findings(&src, &|_, b| {
            let (i, j) = kept(b);
            let s = &mut b.blocks[i].stmts[j];
            let StmtKind::Ref(op) = &mut s.kind else { unreachable!() };
            edit(s.region, op)
        })
    };
    assert_eq!(change(&|_, _| {}), Vec::<String>::new());
    let refused = |what: &str, found: Vec<String>, needle: &str| assert!(found.iter().any(|m| m.contains(needle)), "{what}: no `{needle}` in {found:?}");
    let owner = |to: &dyn Fn(RegionId) -> ArenaTarget| change(&|here, op| if let RefOp::Rehome { owner, .. } = op { *owner = to(here) });

    // Only a region is named, whatever else would resolve to the same arena.
    let (_, bodies) = front(&src);
    let f = bodies.iter().find(|b| b.name == "f").unwrap();
    for other in [ArenaTarget::Current, ArenaTarget::Home(named(f, "r")), ArenaTarget::ObjectArena(named(f, "h")), ArenaTarget::ResultSink, ArenaTarget::Root] {
        refused(&format!("{other:?}"), owner(&|_| other.clone()), ", not a region");
    }
    // The region it is in, and one beside it.
    let around = "is not a region around the statement with an arena of its own";
    refused("its own", owner(&ArenaTarget::Region), around);
    let beside = f.blocks.iter().flat_map(|b| &b.stmts).find_map(|s| if let StmtKind::RegionEnter(r) = s.kind { (r != RegionId(0)).then_some(r) } else { None }).unwrap();
    refused("beside", owner(&|_| ArenaTarget::Region(beside)), "is not open here");
    // It is no conversion, and it is not for a `Ref`.
    let types = "which are not of one `ArenaRef` type";
    for (what, adaptive) in [("to a Ref", true), ("to another target", false)] {
        let found = findings(&src, &|res, b| {
            let (i, j) = kept(b);
            let StmtKind::Ref(RefOp::Rehome { dst, adaptive: flag, .. }) = &mut b.blocks[i].stmts[j].kind else { unreachable!() };
            let ty = &mut b.locals[dst.local.0 as usize].ty;
            let to = if adaptive { res.tcx.arena_ref_inner(*ty).unwrap() } else { *ty };
            (*ty, *flag) = (if adaptive { res.tcx.adap_ref(to) } else { res.tcx.arena_ref(to) }, adaptive);
        });
        refused(what, found, types);
    }
    // Both sides are a `Ref`: the kind of that one is `Back`, which is made anew.
    let both_ref = findings(&src.replace("ArenaRef<", "Ref<"), &|_, b| {
        for s in stmts(b) {
            if let StmtKind::Ref(RefOp::Rehome { keep, .. }) = &mut s.kind {
                assert!(!std::mem::replace(keep, true));
            }
        }
    });
    refused("a Ref", both_ref, types);
    // The lease comes from a temporary that gives it up.
    refused("a copy", change(&|_, op| if let RefOp::Rehome { value, .. } = op { let Operand::Move(p) = value.clone() else { panic!() }; *value = Operand::Copy(p) }), "a moved Ref temporary");
    // Without the flag, or without the statement, the other rules are what they were.
    assert_eq!(change(&|_, op| if let RefOp::Rehome { keep, .. } = op { *keep = false }), Vec::<String>::new());
    refused("nothing", findings(&src, &|_, b| without_rehome(b)), "whose kind it carries at the end of r");
}

/// What a name from before an `if val` holds is good for longer than the arm. It goes on as it is: no handle is made, so none is made too weak.
#[test]
fn a_name_from_before_an_if_val_is_handed_on_as_it_is() {
    let src = "    val a: Ref<Node> = Node(1, None)\n    val t: ArenaRef<Node> = mk()\n    val r: ArenaRef<Node> = if val z = a { t } else { None }\n    return idOf(r)\n}\n";
    accepted(src, |b| assert!(!stmts(b).any(|s| is_rehome(s)), "{b:?}"));
    // Also if it is a name of another arm around that one.
    let inner = "    val a: Ref<Node> = Node(1, None)\n    var i = 0\n    if val y = a {\n        val t: ArenaRef<Node> = mk()\n        val r: ArenaRef<Node> = if val z = a { t } else { None }\n        i = idOf(r)\n    }\n    return i\n}\n";
    accepted(inner, |b| assert!(!stmts(b).any(|s| is_rehome(s)), "{b:?}"));
}

/// The value of a returned `if val` is made for the result in the arm, where its object is still observed, and not for a region in between.
#[test]
fn a_returned_block_is_made_for_the_result_in_the_arm() {
    let src = "    return idOf(f())\n}\nfun f(): ArenaRef<Node> {\n    var m: ArenaRef<Node> = mk()\n    return if val x = m {\n        m = None\n        x.me\n    } else { None }\n}\n";
    let owners = |b: &mut Body| {
        let made: Vec<ArenaTarget> = stmts(b).filter(|s| is_rehome(s)).map(|s| if let StmtKind::Ref(RefOp::Rehome { owner, .. }) = &s.kind { owner.clone() } else { unreachable!() }).collect();
        assert!(!made.is_empty() && made.iter().all(|o| *o == ArenaTarget::ResultSink), "{made:?}");
    };
    for f in findings_in("f", src, owners) {
        assert!(f.is_empty(), "{f:?}");
    }
}

/// The left side of `?:` is made for the region of `?:` only if the target is certainly younger: its arena was made with that region innermost.
#[test]
fn a_target_is_younger_only_than_the_region_it_was_made_in() {
    let src = |assign: &str| {
        format!(
            "    val c = 1\n    val y = K(None, 1)\n    val yr: Ref<K> = y\n    y.id = 2\n    if (c == 1) {{\n        val own = Node(3, None)\n        own.id = 4\n{assign}\n    }}\n    return idOf(y.at)\n}}\n\
             class K {{ at: ArenaRef<Node>\n id: i32 }}\n"
        )
    };
    let owners = |src: &str| {
        let seen = std::cell::RefCell::new(Vec::new());
        accepted(src, |b| {
            seen.borrow_mut().clear();
            for t in b.blocks.iter().filter_map(|x| x.term.as_ref()) {
                if let TermKind::Call { callee, hidden, .. } = &t.kind {
                    if callee == "mk" {
                        seen.borrow_mut().push(hidden.last().unwrap().clone());
                    }
                }
            }
        });
        seen.into_inner()
    };
    // `y` is older than the region of the block. Nothing is said about it there.
    let older = owners(&src("        y.at = mk() ?: None"));
    assert!(matches!(older[..], [ArenaTarget::ObjectArena(_)]), "{older:?}");
    let younger = owners(&src("        val z = K(None, 1)\n        val zr: Ref<K> = z\n        z.id = 2\n        z.at = mk() ?: None"));
    assert!(matches!(younger[..], [ArenaTarget::Region(_)]), "{younger:?}");
}

/// The closure puts another object into `k` while it makes the value for the arena of the old one.
const REPLACED: &str = "    val a: Ref<Node> = Node(1, None)
    var k = K(None)
    val k0: Ref<K> = k
    val f = { ->
        k = K(None)
        val k2: Ref<K> = k
        mk()
    }
    k.peer = if val z = a { f() } else { None }
    return idOf(k.peer)
}
class K { peer: ArenaRef<Node> }
";

/// Accepted counterpart where `f` keeps `k` in place instead of replacing it with an object rooted in `result_sink`.
const REPLACED_KEPT: &str = "    val a: Ref<Node> = Node(1, None)
    var k = K(None)
    val k0: Ref<K> = k
    val f = { ->
        k.peer = None
        val k2: Ref<K> = k
        mk()
    }
    k.peer = if val z = a { f() } else { None }
    return idOf(k.peer)
}
class K { peer: ArenaRef<Node> }
";

/// The object whose arena a call is given and its result is handed on for is copied after the arguments and before the call, into a temporary that both name.
#[test]
fn the_object_a_result_is_made_for_is_frozen_before_the_call() {
    // `k` was replaced by the call, so its name is no name for that arena any more.
    let frozen = |b: &Body| {
        let k = named(b, "k");
        let given: Vec<(usize, Local)> = b.blocks.iter().enumerate().filter_map(|(i, x)| match x.term.as_ref().map(|t| &t.kind) {
            Some(TermKind::CallClosure { hidden, .. }) => hidden.iter().find_map(|a| if let ArenaTarget::ObjectArena(l) = a { Some((i, *l)) } else { None }),
            _ => None,
        }).collect();
        let [(at_call, object)] = given[..] else { panic!("one call for the arena of an object: {given:?}") };
        assert_eq!(b.locals[object.0 as usize].kind, LocalKind::Temp);
        // Nothing comes between the copy and the call, so no argument can replace `k` after it.
        let last = b.blocks[at_call].stmts.last().unwrap();
        assert_eq!(last.kind, StmtKind::Assign(Place::local(object), Rvalue::Use(Operand::Copy(Place::local(k)))));
        let named: Vec<&ArenaTarget> = b.blocks.iter().flat_map(|x| &x.stmts).filter_map(|s| match &s.kind {
            StmtKind::Ref(RefOp::Rehome { owner: owner @ ArenaTarget::ObjectArena(_), value: Operand::Move(_), .. }) => Some(owner),
            _ => None,
        }).collect();
        assert_eq!(named, [&ArenaTarget::ObjectArena(object)]);
        object
    };
    // `REPLACED` is a temporary #566 refusal (24 total): `main$closure0` allocates `K` in a dynamic arena rooted in `result_sink`,
    // not `home(k)`. Keep the structural freeze/sink/Rehome check on `REPLACED` itself and assert the exact #566 findings.
    let object = std::cell::Cell::new(None);
    for f in findings(REPLACED, |b| object.set(Some(frozen(b)))) {
        assert_eq!(
            f,
            vec![
                "SP: the call is handed an arena whose identity is not provable and not every arena it may name is protected",
                "SP: _8 has no proven protection path at the call (its provenance is unknown)",
                "SP: _19 has no proven protection path at the call (its provenance is unknown)",
                "SP: _8 has no proven protection path at the safepoint (its provenance is unknown)",
            ],
            "unexpected #566 refusal shape on REPLACED"
        );
    }
    // The copy takes no lease and roots nothing: that the old arena is there is for SP to prove, and it says so about that temporary.
    let kept_object = std::cell::Cell::new(None);
    accepted(REPLACED_KEPT, |b| kept_object.set(Some(frozen(b))));
    let needle = format!("SP: _{} points into dynamic arena", kept_object.get().unwrap().0);
    let unrooted = |b: &mut Body| {
        let arena = stmts(b).find_map(|s| match &s.kind {
            StmtKind::Alloc { kind: AllocKind::Object { class }, arena: ArenaTarget::Fresh(n), .. } if class == "K" => Some(Local(*n)),
            _ => None,
        }).expect("k has an arena of its own");
        for x in &mut b.blocks {
            x.stmts.retain(|s| !matches!(&s.kind, StmtKind::RegisterStrongRoot { arena: a, .. } if *a == arena));
        }
    };
    for f in findings(REPLACED_KEPT, unrooted) {
        assert!(f.iter().any(|m| m.contains(&needle) && m.contains("that has no protected strong root at the call")), "no `{needle}` in {f:?}");
    }
}

/// The `Store` of the value that a call of the loop or of the block gave goes behind the end of that region.
fn stored_late(b: &mut Body, slot: &str) {
    let slot = named(b, slot);
    let (i, j) = at(b, |s| s.region != RegionId(0) && matches!(&s.kind, StmtKind::Ref(RefOp::Store { slot: p, .. }) if p.local == slot));
    let store = b.blocks[i].stmts.remove(j);
    let (i, j) = at(b, |s| matches!(s.kind, StmtKind::RegionReset { .. } | StmtKind::RegionExit(RegionId(1))));
    // Behind the safepoint as well.
    b.blocks[i].stmts.insert(j + 2, store);
}

/// The result of a call is made for the arenas the call was given, and one of them is that of its region.
#[test]
fn a_call_result_does_not_outlive_the_region_of_the_call() {
    // The region has an arena, so it does end.
    const OWN: &str = "        val own = Node(3, None)\n        own.id = 4\n";
    let run = |body: &str| format!("    val f = {{ -> mk() }}\n    val k = K(None)\n    var r: ArenaRef<Node> = None\n    var i = 0\n{body}\n    return idOf(r) + idOf(k.peer)\n}}\nclass K {{ peer: ArenaRef<Node> }}\n");
    let in_loop = |what: &str| run(&format!("    while (i < 3) {{\n{OWN}        {what}\n        i = i + 1\n    }}"));
    let in_block = |what: &str| run(&format!("    if (i == 0) {{\n{OWN}        {what}\n    }}"));
    let moved_on = |b: &mut Body| {
        let r = named(b, "r");
        let (i, j) = at(b, |s| s.region != RegionId(0) && matches!(&s.kind, StmtKind::Ref(RefOp::Store { slot, .. }) if slot.local == r));
        let StmtKind::Ref(RefOp::Store { value: Operand::Move(from), .. }) = b.blocks[i].stmts[j].kind.clone() else { unreachable!() };
        b.locals.push(b.locals[from.local.0 as usize].clone());
        let next = Place::local(Local(b.locals.len() as u32 - 1));
        insert(b, (i, j), StmtKind::Assign(next.clone(), Rvalue::Use(Operand::Move(from))));
        if let StmtKind::Ref(RefOp::Store { value, .. }) = &mut b.blocks[i].stmts[j + 1].kind {
            *value = Operand::Move(next);
        }
    };
    // The owner it was made for: unknown (the home of a variable), or known (the arena of `k`). By name and through a closure.
    for (what, slot) in [("r = mk()", "r"), ("r = f()", "r"), ("k.peer = mk()", "k"), ("k.peer = f()", "k")] {
        for (src, end) in [(in_loop(what), "reset"), (in_block(what), "end")] {
            accepted(&src, |_| {});
            refused(&src, |b| stored_late(b, slot), &format!("whose kind it carries at the {end} of r1"));
        }
    }
    // Handed on by a temporary, and joined with a value that is good for longer.
    accepted(&in_loop("r = mk()"), moved_on);
    refused(&in_loop("r = mk()"), |b| (moved_on(b), stored_late(b, "r")).1, "whose kind it carries at the reset of r1");
    for either in ["r = k.peer ?: mk()", "r = mk() ?: k.peer"] {
        accepted(&in_loop(either), |_| {});
        refused(&in_loop(either), |b| stored_late(b, "r"), "whose kind it carries at the reset of r1");
    }
}

/// The other side of a call: the caller takes the result for one made in an arena it gave.
#[test]
fn a_returned_handle_does_not_depend_on_the_function() {
    for (body, needle) in [
        ("    val o = same(Node(7, None))\n    val h: ArenaRef<Node> = o\n    o.me = h\n    return o.me", "the returned Ref outlives the arena Lex(RegionId(0)) whose kind it carries"),
        ("    var i = 0\n    while (i < 3) {\n        i = i + 1\n        if (i == 2) { return mk() }\n    }\n    return None", "the returned Ref outlives the arena Lex(RegionId("),
        ("    val m = mk()\n    if val x = m { return x.me }\n    return None", ENDED),
    ] {
        let src = format!("    return idOf(f())\n}}\nfun f(): ArenaRef<Node> {{\n{body}\n}}\n");
        accepted(&src, |_| {});
        for f in findings_in("f", &src, without_rehome) {
            assert!(f.iter().any(|m| m.contains(needle)), "no `{needle}` in {f:?}");
        }
    }
}

#[test]
fn what_is_reached_from_an_observed_object_depends_on_the_observation_too() {
    let through = |read: &str| {
        format!(
            "    var m: ArenaRef<Hold> = hold()\n    val r: ArenaRef<Node> = if val x = m {{\n{read}\n    }} else {{ None }}\n    return idOf(r)\n}}\n\
             class Hold {{ n: Node\n e: E }}\nenum E {{\n    P\n    Q(k: Node)\n}}\n\
             fun hold(): ArenaRef<Hold> {{ return Hold(Node(7, None), E.Q(Node(7, None))) }}\n"
        )
    };
    let released = |b: &mut Body| {
        let (obs, rehome) = (observation(b), at(b, is_rehome));
        insert(b, rehome, StmtKind::ObservationRelease(obs));
    };
    for read in [
        "        val q = x.n\n        q.me",
        "        when (x.e) {\n            E.Q(k) => { k.me }\n            E.P => { None }\n        }",
    ] {
        accepted(&through(read), |_| {});
        refused(&through(read), released, "and outlives its release");
    }
    // A call may hand back its argument.
    let call = "    var m: ArenaRef<Node> = mk()\n    val r: ArenaRef<Node> = if val x = m {\n        val q = same(Node(9, None))\n        q.me\n    } else { None }\n    return idOf(r)\n}\n";
    accepted(call, |_| {});
    refused(
        call,
        |b| {
            let x = observed_object(b);
            for t in b.blocks.iter_mut().filter_map(|x| x.term.as_mut()) {
                if let TermKind::Call { callee, args, .. } = &mut t.kind {
                    if callee == "same" {
                        args[0] = Operand::Copy(Place::local(x));
                    }
                }
            }
            released(b);
        },
        "and outlives its release",
    );
}

/// A holder says nothing about an object that a call made: the holder is rooted outside, the object is not.
#[test]
fn an_object_in_a_field_or_a_payload_is_not_the_one_that_holds_it() {
    let block = |read: &str| {
        format!(
            "    val r: ArenaRef<Node> = if (true) {{\n{read}\n    }} else {{ None }}\n    return idOf(r)\n}}\n\
             class Box {{ n: Node }}\nenum E {{\n    P\n    Q(k: Node)\n}}\nfun made(): Node {{ return Node(7, None) }}\n"
        )
    };
    for read in [
        "        val b = Box(same(Node(7, None)))\n        b.n.me",
        "        val b = Box(same(Node(7, None)))\n        val q = b.n\n        q.me",
        "        val e = E.Q(same(Node(7, None)))\n        when (e) {\n            E.Q(k) => { k.me }\n            E.P => { None }\n        }",
        // Nothing was given to the call: the object is in an arena of the block's region at best.
        "        val q = made()\n        q.me",
    ] {
        accepted(&block(read), |_| {});
        refused(&block(read), without_rehome, ARENA_ENDS);
    }
    // One built with its holder, and rooted outside, is proven to stay.
    accepted(&block("        val b = Box(Node(7, None))\n        val h: ArenaRef<Node> = b.n\n        b.n.me = h\n        b.n.me"), without_rehome);
}

/// The object of the observation.
fn observed_object(b: &mut Body) -> Local {
    stmts(b).find_map(|s| if let StmtKind::Observe { object, .. } = &s.kind { Some(*object) } else { None }).expect("an observation")
}

#[test]
fn a_side_of_elvis_is_picked_before_its_handle_is_made() {
    let src = fs::read_to_string(dir().join("elvis_left.bork")).unwrap();
    for (kind, src) in both(&src) {
        let (_, bodies) = front(&src);
        let main = bodies.iter().find(|b| b.name == "main").unwrap();
        let block = |pick: &dyn Fn(&Statement) -> bool| main.blocks.iter().position(|x| x.stmts.iter().any(pick)).unwrap();
        let asks = block(&|s| matches!(s.kind, StmtKind::Ref(RefOp::IsNone { .. })));
        let makes = block(&|s| is_arm(main, s.region) && is_rehome(s));
        let Some(TermKind::Switch { otherwise, .. }) = main.blocks[asks].term.as_ref().map(|t| &t.kind) else { panic!("{kind}: no choice after the question") };
        assert_eq!(makes, otherwise.0 as usize, "{kind}: the handle is made on the side that was picked");
    }
}

#[test]
fn in_a_loop_the_slot_of_an_observation_is_new_each_time() {
    accepted(OBSERVED_IN_LOOP, |_| {});
    // The next iteration reads what the one before got, first thing after it observed again.
    refused(
        OBSERVED_IN_LOOP,
        |b| {
            let (i, j) = read_of_t(b);
            let (read, store) = (b.blocks[i].stmts.remove(j), b.blocks[i].stmts.remove(j));
            let (i, j) = at(b, |s| matches!(s.kind, StmtKind::ObservationRegister { .. }));
            b.blocks[i].stmts.splice(j + 1..j + 1, [read, store]);
            // On the way into the loop `t` is `None`.
            let (t, start) = (named(b, "t"), at(b, |s| s.kind == StmtKind::RegionEnter(RegionId(0))));
            insert(b, (start.0, start.1 + 1), StmtKind::Assign(Place::local(t), Rvalue::Use(Operand::Const(Const::None))));
        },
        "is read after observation",
    );
}

/// #534: a name or a call of a block with an arena of its own stays refused where the place the value goes to is not known to be as old as the
/// region around the block: a field of an object that a call gave, also on the left of `?:`. docs/mir/data/534 has the list.
#[test]
fn what_goes_to_a_place_of_unknown_age_is_not_handed_out() {
    const OWN: &str = "        val w: Ref<Node> = Node(3, None)\n        val w2 = w\n";
    let main = |value: &str| format!("    val y = same(Node(1, None))\n{value}\n    return idOf(y.me)\n}}\n");
    let name = format!("(if (true) {{\n{OWN}        val t: ArenaRef<Node> = mk()\n        t\n    }} else {{ None }})");
    let call = format!("(if (true) {{\n{OWN}        mk()\n    }} else {{ None }})");
    for block in [name, call] {
        let block = block.replace("else { None }", "else { none }");
        let main = |value: &str| main(&format!("    val none: ArenaRef<Node> = None\n{value}"));
        for value in [format!("    y.me = {block}"), format!("    y.me = {block} ?: mk()")] {
            refused(&main(&value), |_| {}, "whose kind it carries");
        }
        // The same block is handed out to a `val`.
        accepted(&format!("    val none: ArenaRef<Node> = None\n    val r: ArenaRef<Node> = {block}\n    return idOf(r)\n}}\n"), |_| {});
    }
}

// #552: `?:` and `!!` on an `Option<T>` whose `T` is a reference. The programs that end with an exit code are the `option_payload_*` fixtures.

#[cfg(feature = "codegen")]
const PAYLOAD: &str = "class Node { id: i32 }
class Expired { node: ArenaRef<Node>\n parent: ArenaRef<Node> }
fun idOf(r: ArenaRef<Node>): i32 { return if val x = r { x.id } else { 0 - 1 } }
fun fallback<T>(y: T): T {
    println(99)
    return y
}
fun mk<T>(x: T): Option<T> { return Some(x) }
fun elvis<T>(x: T, y: T): T {
    val s: Option<T> = Some(x)
    return s ?: fallback(y)
}
fun bang<T>(x: T, y: T): T {
    val s: Option<T> = Some(x)
    return s!!
}
fun twice<T>(x: T, y: T): T {
    val s: Option<T> = Some(x)
    val first: T = s!!
    val second: T = s ?: first
    return s!!
}
fun called<T>(x: T, y: T): T { return mk(x) ?: fallback(y) }
fun none<T>(x: T, y: T): T {
    val s: Option<T> = None
    return s ?: fallback(y)
}
";

/// Prints what the result of `shape` names, then what it adds to the strong and weak counts of `object` while it is held and after that.
#[cfg(feature = "codegen")]
fn held(shape: &str, object: &str) -> String {
    format!(
        "fun main(): i32 {{
    val a: ArenaRef<Node> = Node(12)
    val b: ArenaRef<Node> = Node(30)
    val s = strongCount({object})
    val w = weakCount({object})
    {{
        val r: ArenaRef<Node> = {shape}(a, b)
        println(idOf(r))
        println(strongCount({object}) - s)
        println(weakCount({object}) - w)
    }}
    println(strongCount({object}) - s)
    println(weakCount({object}) - w)
    return 0
}}
"
    )
}

/// Output of an `-g` run under every collector of `ALL_MODES`; the lease audit must be complete, clean and with nothing outstanding.
#[cfg(feature = "codegen")]
fn output(name: &str, src: &str) -> String {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bork-552").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let (input, bin) = (dir.join("main.bork"), dir.join("bin"));
    fs::write(&input, src).unwrap();
    let build = std::process::Command::new(env!("CARGO_BIN_EXE_bork")).args(["build", "-g", "-o"]).arg(&bin).arg(&input).output().unwrap();
    assert!(build.status.success(), "{name}: {}", String::from_utf8_lossy(&build.stderr));
    let runs: Vec<String> = common::ALL_MODES
        .iter()
        .filter(|(_, debug, ..)| *debug)
        .map(|(tag, _, _, gc)| {
            let mut run = std::process::Command::new(&bin);
            run.env_remove("BORK_ADAPTIVE_GC_EAGER").env_remove("BORK_ARENA_STATS").env("BORK_LEASE_AUDIT", "1");
            run.env("BORK_ADAPTIVE_GC", gc.expect("an audited mode names its collector"));
            let out = run.output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(0), "{name} {tag}: {stderr}");
            let report = common::parse_audit_report(&stderr).unwrap_or_else(|e| panic!("{name} {tag}: {e}"));
            assert_eq!(report["outstanding"], 0, "{name} {tag}");
            String::from_utf8(out.stdout).unwrap()
        })
        .collect();
    assert!(runs.iter().all(|r| *r == runs[0]), "{name}: the collectors differ: {runs:?}");
    runs[0].clone()
}

/// The result alone holds `(0, +1)` for `ArenaRef` (a `Weak` handle, no lease) and `(+1, 0)` for `Ref` (RFC 0008 5.2), as `none` shows.
/// The second count of a `Some` is not a semantic invariant: it is the `Option` slot that still lives, for `Ref` because it gets an arena
/// of its own rooted in the caller's (#548), for both kinds when a call made it in the caller's arena. Expect to update those after #548.
#[cfg(feature = "codegen")]
#[test]
fn an_option_payload_gives_its_result_one_lease() {
    for (shape, object, printed, arena_ref, adaptive) in [
        ("elvis", "a", "12\n", "0\n1\n", "2\n0\n"),
        ("bang", "a", "12\n", "0\n1\n", "2\n0\n"),
        ("twice", "a", "12\n", "0\n1\n", "2\n0\n"),
        ("called", "a", "12\n", "0\n2\n", "2\n0\n"),
        ("none", "b", "99\n30\n", "0\n1\n", "1\n0\n"),
    ] {
        for ((kind, src), counts) in both(&format!("{PAYLOAD}{}", held(shape, object))).into_iter().zip([arena_ref, adaptive]) {
            assert_eq!(output(&format!("{shape}_{kind}"), &src), format!("{printed}{counts}0\n0\n"), "{shape} ({kind})");
        }
    }
}

/// An empty or expired payload is still `Some`: no fallback runs and `!!` does not stop.
#[cfg(feature = "codegen")]
#[test]
fn an_empty_or_expired_payload_is_still_some() {
    let empty = "fun main(): i32 {
    val none: ArenaRef<Node> = None
    val b: ArenaRef<Node> = Node(30)
    println(idOf(elvis(none, b)))
    println(idOf(bang(none, b)))
    return 0
}
";
    for (kind, src) in both(&format!("{PAYLOAD}{empty}")) {
        assert_eq!(output(&format!("empty_{kind}"), &src), "-1\n-1\n", "{kind}");
    }
    // Only a plain `ArenaRef` expires: `parent` dies with its block.
    let expired = "class Child { parent: ArenaRef<Node> }
fun main(): i32 {
    var saved: ArenaRef<Child> = None
    {
        val parent: ArenaRef<Node> = Node(1)
        val child: ArenaRef<Child> = Child(parent)
        saved = child
    }
    val b: ArenaRef<Node> = Node(30)
    if val c = saved {
        println(idOf(c.parent))
        println(idOf(elvis(c.parent, b)))
        println(idOf(bang(c.parent, b)))
    }
    return 0
}
";
    assert_eq!(output("expired", &format!("{PAYLOAD}{expired}")), "-1\n-1\n-1\n");
}

/// The regression for a scalar payload: `return s!!` and `return s ?: 0` put the `Option` in a result arena the function does not have.
#[cfg(feature = "codegen")]
#[test]
fn a_scalar_read_from_an_option_needs_no_result_arena() {
    let written = |e: &str| format!("fun main(): i32 {{\n    val s: i32? = Some(5)\n    return {e}\n}}\n");
    let generic = |e: &str| format!("fun g<T>(x: T, y: T): T {{\n    val s: Option<T> = Some(x)\n    return {e}\n}}\nfun main(): i32 {{ return g(5, 0) }}\n");
    for (name, src) in [("bang", written("s!!")), ("elvis", written("s ?: 0")), ("generic_bang", generic("s!!")), ("generic_elvis", generic("s ?: y"))] {
        common::run_all_modes(&format!("scalar_{name}"), &src, 5);
    }
}

const NONE_UNWRAP: &str = "class Node { id: i32 }
fun g<T>(y: T): T {
    val s: Option<T> = None
    return s!!
}
fun main(): i32 {
    val a: ArenaRef<Node> = Node(12)
    val r: ArenaRef<Node> = g(a)
    return 0
}
";

/// The runtime abort carries no message, so the reason is checked on the MIR.
#[test]
fn not_null_assert_on_none_stops_for_that_reason() {
    for (kind, src) in both(NONE_UNWRAP) {
        let (_, bodies) = front(&src);
        let g = bodies.iter().find(|b| b.name.starts_with("g<")).unwrap();
        let none = g.blocks.iter().find_map(|b| match &b.term.as_ref()?.kind {
            TermKind::Match { arms, .. } => Some(arms[1].target),
            _ => None,
        });
        assert_eq!(g.blocks[none.expect("a match").0 as usize].term.as_ref().unwrap().kind, TermKind::Abort(AbortReason::NullUnwrap), "{kind}");
    }
}

#[cfg(all(unix, feature = "codegen"))]
#[test]
fn not_null_assert_on_none_aborts() {
    use std::os::unix::process::ExitStatusExt;
    for (kind, src) in both(NONE_UNWRAP) {
        let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bork-552").join(format!("abort_{kind}"));
        fs::create_dir_all(&dir).unwrap();
        let (input, bin) = (dir.join("main.bork"), dir.join("bin"));
        fs::write(&input, src).unwrap();
        assert!(std::process::Command::new(env!("CARGO_BIN_EXE_bork")).args(["build", "-o"]).arg(&bin).arg(&input).status().unwrap().success());
        assert_eq!(std::process::Command::new(&bin).status().unwrap().signal(), Some(6), "{kind}: SIGABRT");
    }
}

const RETURNED_PAYLOAD: &str = "class Node { id: i32 }
fun mk<T>(x: T): Option<T> { return Some(x) }
fun local<T>(x: T): T {
    val s: Option<T> = Some(x)
    return s!!
}
fun looped<T>(x: T, y: T): T {
    var i = 0
    while (i < 3) {
        if (i == 2) { return mk(x) ?: y }
        i = i + 1
    }
    return y
}
fun main(): i32 {
    val a: ArenaRef<Node> = Node(12)
    val r: ArenaRef<Node> = local(a)
    val q: ArenaRef<Node> = looped(a, a)
    return 0
}
";

/// Only the payload is returned, so the `Option` stays out of the caller's arena.
#[test]
fn the_option_behind_a_returned_payload_is_not_built_for_the_caller() {
    for (kind, src) in both(RETURNED_PAYLOAD) {
        let (_, bodies) = front(&src);
        let function = |prefix: &str| bodies.iter().find(|b| b.name.starts_with(prefix)).unwrap();
        let slots: Vec<&ArenaTarget> = function("local<")
            .blocks
            .iter()
            .flat_map(|b| &b.stmts)
            .filter_map(|s| match &s.kind {
                StmtKind::Alloc { kind: AllocKind::EnumSlot { .. }, arena, .. } => Some(arena),
                _ => None,
            })
            .collect();
        assert!(!slots.is_empty() && slots.iter().all(|a| **a != ArenaTarget::ResultSink), "{kind}: {slots:?}");
        let call = function("looped<").blocks.iter().find_map(|b| match &b.term.as_ref()?.kind {
            TermKind::Call { callee, hidden, .. } if callee.starts_with("mk<") => Some(hidden.clone()),
            _ => None,
        });
        assert!(!call.expect("the call of mk").contains(&ArenaTarget::ResultSink), "{kind}");
    }
}

/// The clone of the payload is the only lease the result has: without it, with a second one or with an early drop the body is refused.
#[test]
fn the_payload_lease_is_taken_once_and_kept_until_it_is_used() {
    let is_clone = |s: &Statement| matches!(&s.kind, StmtKind::Ref(RefOp::Clone { src: Operand::Copy(p), .. }) if p.proj.iter().any(|x| matches!(x, Proj::Variant(_))));
    let refused = |edit: &dyn Fn(&mut Vec<Statement>, usize), needle: &str| {
        for (kind, src) in both(RETURNED_PAYLOAD) {
            let (res, mut bodies) = front(&src);
            let body = bodies.iter_mut().find(|b| b.name.starts_with("local<")).unwrap();
            let (b, i) = at(body, is_clone);
            edit(&mut body.blocks[b].stmts, i);
            let sums = Summaries::of(&bodies, &res.tcx);
            let found: Vec<String> = bodies.iter().flat_map(|b| verify_executable_with(b, &res.tcx, &sums)).map(|e| e.message).collect();
            assert!(found.iter().any(|m| m.contains(needle)), "{kind}: no `{needle}` in {found:?}");
        }
    };
    refused(&|stmts, i| drop(stmts.remove(i)), "used while not live");
    refused(&|stmts, i| stmts.insert(i, stmts[i].clone()), "overwritten before being consumed");
    refused(
        &|stmts, i| {
            let mut early = stmts[i].clone();
            let StmtKind::Ref(RefOp::Clone { dst, .. }) = &early.kind else { unreachable!() };
            early.kind = StmtKind::Ref(RefOp::Drop(Operand::Move(dst.clone())));
            stmts.insert(i + 1, early);
        },
        "used while not live",
    );
}

/// The payload goes to the region around its block as any value of a block does: an `ArenaRef` keeps its class, a `Ref` is made anew.
#[test]
fn a_payload_that_leaves_a_block_is_kept_only_as_an_arena_ref() {
    let src = fs::read_to_string(dir().join("option_payload_blocks.bork")).unwrap();
    for (kind, src) in both(&src) {
        let (_, bodies) = front(&src);
        let kept: Vec<bool> = bodies
            .iter()
            .flat_map(|body| body.blocks.iter().flat_map(|x| &x.stmts).map(move |s| (body, s)))
            .filter_map(|(body, s)| match &s.kind {
                StmtKind::Ref(RefOp::Rehome { owner: ArenaTarget::Region(_), keep, .. }) if is_arm(body, s.region) => Some(*keep),
                _ => None,
            })
            .collect();
        assert_eq!(kept, vec![kind == "arena"; 4], "{kind}");
    }
}

/// #534 (#533, PR 2): a `Rehome` whose owner is `home(t)` for a local homed variable `t` carries `t`'s lexical region
/// alongside the unknown carrier, so it is refused when `t`'s region ends before the result is used.
#[test]
fn rehome_to_home_of_a_local_keeps_that_locals_region() {
    let main = "    val gate: Ref<Node> = Node(1, None)\n    val outer: ArenaRef<Node> = None\n    val r: ArenaRef<Node> = if val z = gate {\n        val t: ArenaRef<Node> = None\n        val _u = idOf(t)\n        z.me\n    } else { None }\n    return idOf(r)\n}\n";
    let set_home = |name: &'static str| {
        move |b: &mut Body| {
            let local = named(b, name);
            let (bi, si) = at(b, |s| is_rehome(s) && s.region != RegionId(0));
            let StmtKind::Ref(RefOp::Rehome { owner, keep, .. }) = &mut b.blocks[bi].stmts[si].kind else { unreachable!() };
            *owner = ArenaTarget::Home(local);
            *keep = false;
        }
    };
    accepted(main, |_| {});
    accepted(main, set_home("outer"));
    refused(main, set_home("t"), "outlives the arena Lex(RegionId(");
}
