//! #447 Task 3: where a collection runs relative to a Weak observation, proved WITHOUT a per-poll trace (the runtime prints one
//! aggregated `bork gc stats` line). Evidence: (1) the executable MIR order of root drop / observation pin / safepoints; (2) the
//! generated LLVM, where an emission-level mutation keeps or erases chosen `bork_gc_poll` calls after MIR verification (as
//! `generated_safepoint.rs` does for the latch), so one program yields one controlled phase; (3) exact `polls` / `collections` /
//! `arenas_destroyed` / `blocked` of the real executable under Off, pending-driven and EAGER. Part 3 (#448) owns consolidated
//! exact counts; the numbers asserted here are the ones it should reuse. Public AdaptiveRef stays gated: the opt-in only lifts
//! the capability gate, the MIR verifiers still run.
#![cfg(feature = "codegen")]

use std::path::{Path, PathBuf};
use std::process::Command;

use bork::codegen::llvm::{build_bodies, emit_module_from, write_object};
use bork::frontend::check;
use inkwell::context::Context;
use inkwell::values::{AnyValue, CallSiteValue};

mod common;
use common::gc_stats;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/adaptive_refs_pending").join(name)
}

/// One directory per test invocation (test name + process id), so parallel tests and repeated runs never share a binary.
fn scratch(name: &str) -> PathBuf {
    let thread = std::thread::current();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bork-adaptive-timing").join(format!("{}-{}", thread.name().unwrap_or("t").replace("::", "-"), std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// Every test sets the same value, so the in-process opt-in read by `build_bodies` cannot race.
fn opt_in() {
    std::env::set_var("BORK_EXPERIMENTAL_ADAPTIVE_REF", "1");
}

/// Executable MIR of `main` as printed by the production CLI (`bork build --emit-mir`).
fn main_mir(name: &str) -> Vec<String> {
    let out = scratch(&format!("{name}.mir"));
    let status = Command::new(env!("CARGO_BIN_EXE_bork")).env("BORK_EXPERIMENTAL_ADAPTIVE_REF", "1").args(["build", "--emit-mir", "-o"]).arg(&out).arg(fixture(name)).status().unwrap();
    assert!(status.success(), "{name}: emit-mir failed");
    let text = std::fs::read_to_string(out).unwrap();
    let start = text.find("fn main ").expect("main");
    let body = &text[start..];
    body[..body.find("\n}\n").expect("end of main") + 2].lines().map(|l| l.trim().to_string()).collect()
}

fn main_mir_text(name: &str) -> String {
    let out = scratch(&format!("{name}.full.mir"));
    let status = Command::new(env!("CARGO_BIN_EXE_bork")).env("BORK_EXPERIMENTAL_ADAPTIVE_REF", "1").args(["build", "--emit-mir", "-o"]).arg(&out).arg(fixture(name)).status().unwrap();
    assert!(status.success(), "{name}: emit-mir failed");
    std::fs::read_to_string(out).unwrap()
}

fn at(lines: &[String], needle: &str, from: usize) -> usize {
    from + lines[from..].iter().position(|l| l.starts_with(needle)).unwrap_or_else(|| panic!("`{needle}` not found after line {from}"))
}

/// Which MIR blocks hold a safepoint: `bbN: ... collection_safepoint ...`.
fn safepoint_blocks(lines: &[String]) -> Vec<usize> {
    let (mut block, mut found) = (None, Vec::new());
    for l in lines {
        if let Some(n) = l.strip_prefix("bb").and_then(|r| r.strip_suffix(':')).and_then(|n| n.parse().ok()) {
            block = Some(n);
        } else if l == "collection_safepoint" {
            found.push(block.expect("safepoint inside a block"));
        }
    }
    found
}

/// Which polls survive in the emitted LLVM of `main`.
enum Keep {
    All,
    /// Only the polls of these MIR blocks (the LLVM `bbN` that branches to its `gc.poll`).
    Only(Vec<usize>),
    /// All but the polls of these MIR blocks.
    Without(Vec<usize>),
}

fn build(name: &str, keep: Keep, label: &str) -> PathBuf {
    opt_in();
    let source = std::fs::read_to_string(fixture(name)).unwrap();
    let checked = check(&source);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.as_ref().unwrap(), checked.report.as_ref().unwrap());
    let mut tcx = checked.tcx.clone();
    let mono = bork::mono::monomorphize(hir, &mut tcx, report).expect("monomorphizes");
    let bodies = build_bodies(&mono, &tcx).expect("the production MIR passes the executable verifier");
    let context = Context::create();
    let module = emit_module_from(&context, &mono, &tcx, None, bodies).expect("emit");
    let main = module.get_function("main").expect("main");
    let poll_call = |i: &inkwell::values::InstructionValue<'_>| CallSiteValue::try_from(*i).ok().and_then(|c| c.get_called_fn_value()).is_some_and(|f| f.get_name().to_bytes() == b"bork_gc_poll");
    let blocks = main.get_basic_blocks();
    let total: usize = blocks.iter().map(|b| b.get_instructions().filter(|i| poll_call(i)).count()).sum();
    let mut erased = 0;
    let mut seen = 0;
    for home in &blocks {
        let name = home.get_name().to_string_lossy().into_owned();
        let Some(n) = name.strip_prefix("bb").and_then(|n| n.parse::<usize>().ok()) else { continue };
        let Some(term) = home.get_terminator().map(|t| t.print_to_string().to_string()) else { continue };
        // The home block ends in `br i1 %gc.is_pending, label %gc.pollK, label %gc.doneK`.
        let Some(poll) = blocks.iter().find(|b| {
            let bn = b.get_name().to_string_lossy().into_owned();
            bn.starts_with("gc.poll") && term.contains("gc.is_pending") && term.contains(&format!("%{bn},"))
        }) else { continue };
        seen += 1;
        let erase = match &keep {
            Keep::All => false,
            Keep::Only(only) => !only.contains(&n),
            Keep::Without(without) => without.contains(&n),
        };
        if erase {
            for call in poll.get_instructions().filter(|i| poll_call(i)).collect::<Vec<_>>() {
                call.erase_from_basic_block();
                erased += 1;
            }
        }
    }
    assert_eq!(seen, total, "every generated poll must belong to a MIR block bbN (a block with two safepoints would hide one)");
    module.verify().expect("module still verifies");
    let _ = erased;
    let object = scratch(&format!("{label}.o"));
    write_object(&module, &object).expect("object");
    let bin = scratch(label);
    bork::codegen::link_executable(&object, &bin).expect("link");
    bin
}

struct Out {
    code: i32,
    stdout: String,
    polls: u64,
    blocked: u64,
    collections: u64,
    destroyed: u64,
}

fn run(bin: &Path, collector: &str) -> Out {
    let mut cmd = Command::new(bin);
    cmd.env_remove("BORK_ADAPTIVE_GC").env_remove("BORK_ADAPTIVE_GC_EAGER").env("BORK_ARENA_STATS", "1");
    match collector {
        "off" => {}
        "pending" => {
            cmd.env("BORK_ADAPTIVE_GC", "tracing");
        }
        _ => {
            cmd.env("BORK_ADAPTIVE_GC", "tracing").env("BORK_ADAPTIVE_GC_EAGER", "1");
        }
    }
    let o = cmd.output().unwrap();
    let stderr = String::from_utf8_lossy(&o.stderr).into_owned();
    let stats = gc_stats(&stderr).unwrap().unwrap_or(common::GcStats { polls: 0, blocked: 0, collections: 0, arenas_destroyed: 0, backward_seen: 0 });
    eprintln!("TIMING {} {collector}: code={:?} stdout={:?} {}", bin.file_name().unwrap().to_string_lossy(), o.status.code(), String::from_utf8_lossy(&o.stdout), stderr.lines().find(|l| l.starts_with("bork gc stats")).unwrap_or("no gc stats"));
    Out { code: o.status.code().unwrap(), stdout: String::from_utf8_lossy(&o.stdout).into_owned(), polls: stats.polls, blocked: stats.blocked, collections: stats.collections, destroyed: stats.arenas_destroyed }
}

/// Label (`bbN`) of the MIR block containing line `at`.
fn block_of(lines: &[String], at: usize) -> usize {
    (0..=at).rev().find_map(|i| lines[i].strip_prefix("bb").and_then(|r| r.strip_suffix(':')).and_then(|n| n.parse().ok())).expect("a block label above")
}

/// PIN PROTECTION: the Weak is observed while `h.slot` still holds the cycle; the root is dropped inside the observation. The pin
/// spans the root drop and the latch polls of its loop, is released at `region_exit r3`, and only then do the later polls run.
#[test]
fn mir_orders_root_drop_pin_latch_poll_and_release() {
    let mir = main_mir("weak_pin_protects_cycle.bork");
    let pin = at(&mir, "observation_register current _21", 0);
    let drop_root = at(&mir, "ref_store_adaptive _3.0 owner=object_arena(_3) none", pin);
    assert!(!mir[pin..drop_root].iter().any(|l| l == "collection_safepoint"), "no poll between the pin and the root drop");
    let latch = at(&mir, "collection_safepoint", drop_root);
    let use_after = at(&mir, "_14 = copy _22.0", latch);
    let release = at(&mir, "region_exit r3", use_after);
    let post_release_poll = at(&mir, "collection_safepoint", release);
    assert!(drop_root < latch && latch < use_after && use_after < release && release < post_release_poll);
    assert_eq!(mir[latch + 1], "goto bb9", "the latch jumps back to the loop header");
}

/// RESURRECTION: the last root is removed BEFORE the Weak observation and no collecting safepoint lies between the drop and the
/// inner upgrade; the pin then spans the latch polls of its loop and is released at its region exit.
#[test]
fn mir_orders_root_drop_before_the_weak_upgrade_without_a_poll() {
    let mir = main_mir("weak_resurrected_then_released.bork");
    let drop_root = at(&mir, "ref_store_adaptive _3.0 owner=object_arena(_3) none", at(&mir, "region_exit r1", 0));
    let outer = at(&mir, "observation_register current", drop_root);
    let inner = at(&mir, "observation_register current", outer + 1);
    assert!(!mir[drop_root..inner].iter().any(|l| l == "collection_safepoint"), "a poll between the root drop and the upgrade would collect the cycle first: {:?}", &mir[drop_root..inner]);
    assert!(mir[drop_root..inner].iter().filter(|l| l.starts_with("(") && l.contains("= observe")).count() >= 2, "both observations (witness, then cycle) run before any poll");
    let latch = at(&mir, "collection_safepoint", inner);
    assert!(mir[latch + 1].starts_with("goto bb"), "the first poll after the upgrade is a loop latch");
    let release = at(&mir, "region_exit r3", latch);
    assert!(latch < release && at(&mir, "collection_safepoint", release) > release, "release, then a later poll");
}

fn pin_phase_polls(name: &str) -> (Vec<String>, usize) {
    let mir = main_mir(name);
    let inner = at(&mir, "observation_register current", at(&mir, "observation_register current", 0) + 1);
    let latch = at(&mir, "collection_safepoint", inner);
    let bb = block_of(&mir, latch);
    (mir, bb)
}

/// One program per phase through emission-level mutation. Variants: full, `pinned-only` (only the pin-active latch poll of `main`) and
/// `callee-only` (no poll of `main`; the callee polls of `make`/`watch`/`spin` are untouched). pinned - callee-only is exactly the number
/// of collections run by the pin-active latch: 3 under EAGER (every visit), 1 pending-driven (the batch seeded by the root drop).
/// A reached safepoint does not imply pending work: Off and a gate-closed run never poll.
fn pin_phases(name: &str, label: &str) {
    let (_, latch_bb) = pin_phase_polls(name);
    let pinned = build(name, Keep::Only(vec![latch_bb]), &format!("{label}-pinned-only"));
    // Baseline: every poll of `main` erased; what remains are the callee polls (`make`, `watch`, `spin`, ...), identical in all variants
    // because only `main` is mutated. The difference to the pinned variant is exactly the pin-active latch polls of `main`.
    let base = build(name, Keep::Only(vec![]), &format!("{label}-callee-only"));
    let full = build(name, Keep::All, &format!("{label}-full"));
    for collector in ["pending", "eager"] {
        let (o, b, f) = (run(&pinned, collector), run(&base, collector), run(&full, collector));
        assert_eq!((o.code, o.stdout.as_str()), (22, "2\n2\n"), "{collector}: the pinned object stays readable and alive");
        assert_eq!((o.blocked, o.destroyed, b.blocked), (0, 0, 0), "{collector}: a real collection with the pin active destroys nothing, blocked=0");
        assert_eq!(o.polls, o.collections, "{collector}: every executed poll collected");
        // The pin spans 3 latch visits. EAGER polls every visit (3 real collections). Pending polls once: the root drop (E1) seeded one batch,
        // the first latch poll consumes it (a real collection with the pin active) and nothing re-seeds work while the cycle stays pinned.
        let want = if collector == "eager" { 3 } else { 1 };
        assert_eq!((o.polls - b.polls, o.collections - b.collections), (want, want), "{collector}: pinned {} / callee-only {} polls", o.polls, b.polls);
        assert_eq!((f.code, f.stdout.as_str(), f.blocked, f.destroyed), (20, "2\n0\n", 0, 2), "{collector}: after the release the cycle is reclaimed");
        assert!(f.collections > o.collections, "{collector}: collections after the release come on top ({} vs {})", f.collections, o.collections);
    }
    let off = run(&full, "off");
    assert_eq!((off.code, off.polls, off.collections), (22, 0, 0), "Off never polls and retains the cycle");
}

#[test]
fn a_collection_runs_while_the_pin_is_held_and_another_after_the_release() {
    pin_phases("weak_pin_protects_cycle.bork", "pin-protects");
}

#[test]
fn a_resurrected_cycle_survives_a_collection_while_pinned_and_is_reclaimed_after_the_release() {
    pin_phases("weak_resurrected_then_released.bork", "resurrect");
}

/// Both holders are the only thing keeping their cycle: `main` never builds it (`build` does, and its frame ends first).
#[test]
fn closure_and_generic_holders_are_built_in_a_callee_frame() {
    for name in ["closure_captures_ref_cycle.bork", "generic_ref_field.bork"] {
        let mir = main_mir(name);
        assert!(mir.iter().any(|l| l.contains("call build(")), "{name}: main calls build");
        assert!(!mir.iter().any(|l| l.contains("call make(")), "{name}: main must not hold construction handles");
    }
}

/// The container fixture's edges live in a buffer grown past its first capacity: `Vec.push` reaches `BufGrow`, with the cycle edge stored
/// as the 6th element (5 empty slots first force 0 -> 4 -> 8). The trace-bearing registration is then exercised by the
/// `BufRefs` mutation (see the evidence file), which this fixture fails.
#[test]
fn the_container_fixture_stores_its_cycle_edge_in_a_grown_buffer() {
    let mir = main_mir_text("container_in_unreachable_graph.bork");
    let reserve = &mir[mir.find("fn Vec.reserveExact<Ref<Owner>>").expect("reserveExact instance")..];
    assert!(reserve[..reserve.find("\n}\n").unwrap()].contains("intrinsic BufGrow("), "growth goes through BufGrow");
    let source = std::fs::read_to_string(fixture("container_in_unreachable_graph.bork")).unwrap();
    assert!(source.contains("while (k < 5)"), "five empty slots precede the edge: 0 -> 4 -> 8");
}

/// #403: the only poll between the root drop and the second Weak check is the loop latch, so erasing it in LLVM (MIR placement and
/// verification untouched) keeps the witness alive in every iteration: the observed trace changes from 10111 to 10000.
#[test]
fn the_latch_poll_decides_when_the_weak_behind_the_backedge_expires() {
    let mir = main_mir("weak_behind_loop_backedge.bork");
    let latches: Vec<_> = (0..mir.len()).filter(|&i| mir[i] == "collection_safepoint" && mir[i + 1].starts_with("goto bb")).collect();
    assert_eq!(latches.len(), 1, "exactly one latch poll: {mir:?}");
    let latch_bb: usize = (0..=latches[0]).rev().find_map(|i| mir[i].strip_prefix("bb").and_then(|r| r.strip_suffix(':')).and_then(|n| n.parse().ok())).unwrap();
    let drop_root = at(&mir, "ref_store_adaptive _3.0 owner=object_arena(_3) none", 0);
    assert!(!mir[drop_root..latches[0]].iter().any(|l| l == "collection_safepoint"), "no poll between the root drop and the latch");
    let full = build("weak_behind_loop_backedge.bork", Keep::All, "backedge-full");
    let mutant = build("weak_behind_loop_backedge.bork", Keep::Without(vec![latch_bb]), "backedge-no-latch");
    for collector in ["pending", "eager"] {
        let f = run(&full, collector);
        let m = run(&mutant, collector);
        assert_eq!((f.code, f.stdout.as_str(), f.blocked), (127, "10111\n", 0), "{collector}");
        assert_eq!((m.code, m.stdout.as_str(), m.blocked), (16, "10000\n", 0), "{collector}: without the latch poll nothing collects before the end");
    }
    // Pending polls 4 and 4: the same count, different places (the work-driven polls move to the end); EAGER loses exactly the 4 latch visits.
    let (fe, me) = (run(&full, "eager"), run(&mutant, "eager"));
    assert_eq!((fe.polls, me.polls), (8, 4), "EAGER: 8 -> 4, exactly the 4 latch visits are lost");
    let (fp, mp) = (run(&full, "pending"), run(&mutant, "pending"));
    assert_eq!((fp.polls, mp.polls), (4, 4), "Pending: 4 -> 4, the same count in different places");
}

/// #448: exact aggregated poll counts of the five Weak programs (baselines of the #452 report, re-measured on the current code) with the
/// observed outcome that each count accompanies. `blocked` is 0 everywhere. These are `polls` of the real executable, not performance data.
#[test]
fn weak_programs_have_exact_poll_counts_and_outcomes() {
    // (program, pending polls, eager polls, pending (exit, stdout), eager (exit, stdout))
    let table: [(&str, u64, u64, (i32, &str)); 5] = [
        ("weak_behind_loop_backedge.bork", 4, 8, (127, "10111\n")),
        ("weak_pin_protects_cycle.bork", 7, 13, (20, "2\n0\n")),
        ("weak_resurrected_then_released.bork", 7, 17, (20, "2\n0\n")),
        ("weak_upgrade_in_guard_rooted.bork", 8, 12, (4, "4\n")),
        ("weak_upgrade_in_guard_unrooted.bork", 4, 9, (1, "1\n")),
    ];
    for (name, pending, eager, (code, stdout)) in table {
        let bin = build(name, Keep::All, &format!("exact-{name}"));
        for (collector, want) in [("pending", pending), ("eager", eager)] {
            let o = run(&bin, collector);
            assert_eq!((o.code, o.stdout.as_str(), o.blocked), (code, stdout, 0), "{name} {collector}");
            assert_eq!(o.polls, want, "{name} {collector}: polls");
        }
    }
}

fn function_mir(name: &str, function: &str) -> Vec<String> {
    let text = main_mir_text(name);
    let start = text.find(&format!("fn {function} ")).unwrap_or_else(|| panic!("no fn {function}"));
    let body = &text[start..];
    body[..body.find("\n}\n").unwrap() + 2].lines().map(|l| l.trim().to_string()).collect()
}

/// The region (`rK`) entered most recently above line `at`.
fn region_above(lines: &[String], at: usize) -> String {
    (0..at).rev().find_map(|i| lines[i].strip_prefix("region_enter ").map(str::to_string)).expect("an enclosing region")
}

/// Observation-slot lifetime ordering: the INNER pin is registered after and released before the OUTER one (lexical nesting), and the
/// early `return` path of `early` releases its pins through the region exits (inner first, a collecting poll after each) before it returns.
#[test]
fn observation_pins_nest_and_the_early_exit_path_releases_them() {
    let mir = function_mir("two_observations_independent.bork", "main");
    // The nested pair: two registered pins whose regions nest (`region rN .. in rM` in the header), in program text order outer < inner.
    let parent: std::collections::HashMap<String, String> = mir.iter().filter_map(|l| {
        let mut w = l.split_whitespace();
        (w.next() == Some("region")).then(|| (w.next().unwrap().to_string(), w.skip(2).next().unwrap_or("").to_string()))
    }).collect();
    let within = |mut r: String, of: &str| loop {
        if r == of { return true; }
        match parent.get(&r) { Some(p) if !p.is_empty() => r = p.clone(), _ => return false }
    };
    let pins: Vec<usize> = (0..mir.len()).filter(|&i| mir[i].starts_with("observation_register current")).collect();
    let (outer, inner) = pins.iter().flat_map(|&o| pins.iter().map(move |&i| (o, i))).find(|&(o, i)| {
        let (ro, ri) = (region_above(&mir, o), region_above(&mir, i));
        o != i && ro != ri && within(ri, &ro)
    }).expect("two nested observation pins");
    let (outer_region, inner_region) = (region_above(&mir, outer), region_above(&mir, inner));
    // Region nesting is the lifetime order: the verifier's region stack exits an inner region before its parent (block text order is not
    // execution order, so exit lines of different blocks are not compared); the linear early-exit path below checks the order itself.
    assert!(within(inner_region.clone(), &outer_region) && inner_region != outer_region, "{inner_region} nests in {outer_region}");
    let early = function_mir("two_observations_independent.bork", "early");
    let (first, second) = (at(&early, "observation_register current", 0), 0);
    let _ = second;
    let second = at(&early, "observation_register current", first + 1);
    let ret = (second..early.len()).find(|&i| early[i] == "return" && early[i - 1] == "collection_safepoint" && early[i - 2].starts_with("region_exit")).expect("the early-return path");
    let tail: Vec<_> = early[second..=ret].iter().filter(|l| l.starts_with("region_exit") || *l == "return").cloned().collect();
    assert_eq!(tail.len(), 4, "inner pin, outer pin and function scope are exited on the early path: {tail:?}");
    assert!(early[second..ret].iter().filter(|l| *l == "collection_safepoint").count() >= 3, "a poll follows each release");
}

/// P1' (RFC 0008, verdict recorded in the #443 plan): the value published into the `Ref` slot is promoted, not rejected. The inner `Node`
/// is allocated in a FRESH dynamic arena of its own (not the block's `current`), and the slot store rehomes into the holder's arena BEFORE
/// the block exits, so the value outlives the block that created it.
#[test]
fn scoped_publication_is_promoted_into_its_own_arena_before_the_block_exits() {
    let mir = function_mir("scoped_publication_attempt.bork", "main");
    let alloc = at(&mir, "_6 = alloc Object { class: \"Node\" } in fresh", 0);
    assert!(!mir[alloc].contains(" in current"), "{}", mir[alloc]);
    let rehome = alloc + mir[alloc..].iter().position(|l| l.contains("ref_rehome_adaptive owner=object_arena(")).expect("the promoting rehome");
    let exit = at(&mir, "region_exit r1", alloc);
    assert!(alloc < rehome && rehome < exit, "promotion happens before the inner block exits");
}

/// The Stack fixture releases its first cycle by OVERWRITE, not by pop: `pop` copies the slot out with `SlotLoad` and only lowers `n`
/// (the slot keeps its handle); `push` then stores into slot 0 with `SlotStore`, which releases the old value.
#[test]
fn stack_pop_copies_the_slot_and_push_overwrites_it() {
    let text = main_mir_text("buf_holds_ref_cycle.bork");
    let body = |name: &str| {
        let start = text.find(&format!("fn {name} ")).unwrap_or_else(|| panic!("no fn {name}"));
        text[start..start + text[start..].find("\n}\n").unwrap()].to_string()
    };
    let pop = body("Stack.pop<Ref<Node>>");
    assert!(pop.contains("intrinsic SlotLoad(") && !pop.contains("SlotDrop") && !pop.contains("SlotTake"), "pop must not release the slot");
    assert!(pop.contains("Stack<Ref<Node>>.n"), "pop lowers n");
    let push = body("Stack.push<Ref<Node>>");
    assert!(push.contains("intrinsic SlotStore("), "push stores into the slot (releasing the old value)");
}

/// Two simultaneously active observations of the SAME cycle: a collecting `spin()` runs while both are pinned, the inner pin is released,
/// another `spin()` runs with only the OUTER pin active and the outer pin still reads its target; only after the outer release does the
/// cycle expire. Polls of `main` are erased (callee-only), so the collections that decide the outcome are exactly the `spin()` ones.
#[test]
fn same_cycle_outer_pin_survives_the_inner_release_and_expires_after_its_own() {
    let mir = main_mir("two_observations_same_cycle.bork");
    let pins: Vec<usize> = (0..mir.len()).filter(|&i| mir[i].starts_with("observation_register current")).collect();
    assert!(pins.len() >= 2, "two observation pins in main: {pins:?}");
    // The nested pair: the later pin sits in a region nested in the earlier pin's region.
    let (outer, inner) = (pins[0], pins[1]);
    let (outer_region, inner_region) = (region_above(&mir, outer), region_above(&mir, inner));
    assert_ne!(outer_region, inner_region);
    let spins: Vec<usize> = (0..mir.len()).filter(|&i| mir[i].contains("call spin(")).collect();
    // Block text order is not execution order, so the placement is asserted by count: the fixture runs spin() before the root drop, under both
    // pins, after the inner release and after the outer release; the behavioural check below (afterInner read while only the outer pin is active,
    // collections > 0 from spin() alone) proves the order, since main's own polls are erased.
    assert!(spins.len() == 4, "spin() runs under both pins and after each release: {spins:?}");

    let name = "two_observations_same_cycle.bork";
    let base = build(name, Keep::Only(vec![]), "same-cycle-callee-only");
    for collector in ["pending", "eager"] {
        let o = run(&base, collector);
        assert_eq!((o.code, o.stdout.as_str(), o.blocked), (0, "2\n2\n2\n1\n1\n", 0), "{collector}");
        assert!(o.collections >= 2 && o.destroyed == 2, "{collector}: collections ran while pinned and reclaimed the cycle after: {} / {}", o.collections, o.destroyed);
    }
    let off = run(&base, "off");
    assert_eq!((off.code, off.stdout.as_str(), off.polls), (0, "2\n2\n2\n0\n0\n", 0));
}

/// Successor blocks of every block of a printed MIR body (every `bbN` named by its last line).
fn block_successors(mir: &[String]) -> std::collections::BTreeMap<usize, Vec<usize>> {
    let mut out = std::collections::BTreeMap::new();
    let mut cur = None;
    for l in mir {
        if let Some(n) = l.strip_prefix("bb").and_then(|r| r.strip_suffix(':')).and_then(|n| n.parse().ok()) {
            cur = Some(n);
            out.insert(n, Vec::new());
        } else if let (Some(c), true) = (cur, l.starts_with("goto bb") || l.starts_with("switch ") || l.contains("-> bb")) {
            let mut v = Vec::new();
            for w in l.split(|ch: char| !ch.is_ascii_alphanumeric()).filter_map(|w| w.strip_prefix("bb").and_then(|n| n.parse::<usize>().ok())) {
                v.push(w);
            }
            out.insert(c, v);
        }
    }
    out
}

/// Edges (from, to) whose target is on the DFS stack from bb0.
fn dfs_back_edges(succs: &std::collections::BTreeMap<usize, Vec<usize>>) -> Vec<(usize, usize)> {
    fn go(n: usize, succs: &std::collections::BTreeMap<usize, Vec<usize>>, stack: &mut Vec<usize>, done: &mut std::collections::BTreeSet<usize>, out: &mut Vec<(usize, usize)>) {
        stack.push(n);
        for &t in succs.get(&n).into_iter().flatten() {
            if stack.contains(&t) {
                out.push((n, t));
            } else if !done.contains(&t) {
                go(t, succs, stack, done, out);
            }
        }
        stack.pop();
        done.insert(n);
    }
    let mut out = Vec::new();
    go(0, succs, &mut Vec::new(), &mut std::collections::BTreeSet::new(), &mut out);
    out
}

/// The upgrade, the end of the observation's life (RegionExit), the poll right after it and the loop latch, in order, for both guard fixtures;
/// then which generated poll the expiry belongs to, by keeping or erasing single polls of `main` in LLVM (MIR and its verification untouched).
/// Exact `polls` per variant (pending, eager): `callee-only` = the polls of `make`/`watch`, identical in every variant.
#[test]
fn guard_fixtures_order_the_upgrade_the_release_and_the_polls_and_name_the_collecting_poll() {
    // (fixture, [variant, pending polls, eager polls, (code, stdout), arenas destroyed]); the rooted cycle is only reclaimed at the end of `main`.
    type Variant = (&'static str, u64, u64, (i32, &'static str), u64);
    let table: [(&str, [Variant; 6]); 2] = [
        ("weak_upgrade_in_guard_rooted.bork", [("full", 8, 12, (4, "4\n"), 2), ("no-exit-poll", 8, 8, (4, "4\n"), 2), ("no-latch-poll", 8, 8, (4, "4\n"), 2), ("callee-only", 2, 2, (4, "4\n"), 0), ("only-exit", 6, 6, (4, "4\n"), 0), ("only-latch", 6, 6, (4, "4\n"), 0)]),
        ("weak_upgrade_in_guard_unrooted.bork", [("full", 4, 9, (1, "1\n"), 2), ("no-exit-poll", 4, 8, (1, "1\n"), 2), ("no-latch-poll", 4, 5, (1, "1\n"), 2), ("callee-only", 2, 2, (4, "4\n"), 0), ("only-exit", 3, 3, (1, "1\n"), 2), ("only-latch", 3, 6, (1, "1\n"), 2)]),
    ];
    for (name, counts) in table {
        let mir = main_mir(name);
        // Order: upgrade (`observe`) -> pin (`observation_register`) -> region exit -> the poll right after it -> ... -> latch poll (`goto`).
        let upgrade = mir.iter().position(|l| l.contains("= observe ")).expect("the upgrade");
        let reg = at(&mir, "observation_register current", upgrade);
        let exit = at(&mir, "region_exit", reg);
        assert_eq!(mir[exit + 1], "collection_safepoint", "{name}: the observation's region exit is followed by a safepoint");
        assert!(!mir[reg..exit].iter().any(|l| l == "collection_safepoint"), "{name}: no poll while the observation is pinned");
        // The latch poll is a poll in a block whose `goto` is a DFS BACK edge of the block graph from bb0 (its target is still on the stack: the
        // loop header). Block numbers are not execution order, so a numeric comparison would also accept `bb9 -> bb7`.
        let succs = block_successors(&mir);
        let back_edges = dfs_back_edges(&succs);
        let backedges: Vec<usize> = (0..mir.len())
            .filter(|&i| mir[i] == "collection_safepoint" && mir[i + 1].starts_with("goto bb") && back_edges.contains(&(block_of(&mir, i), mir[i + 1]["goto bb".len()..].parse::<usize>().unwrap())))
            .collect();
        assert_eq!(backedges.len(), 1, "{name}: exactly one poll sits on a loop back edge: {backedges:?}");
        let latch = backedges[0];
        assert_ne!(latch, exit + 1, "{name}: the latch poll is another poll than the post-exit one");
        let (exit_bb, latch_bb) = (block_of(&mir, exit + 1), block_of(&mir, latch));
        // Execution order: from the post-exit poll the chain of unconditional jumps reaches the latch block, so the exit poll runs first.
        let mut cur = exit_bb;
        for _ in 0..mir.len() {
            if cur == latch_bb {
                break;
            }
            let start = mir.iter().position(|l| *l == format!("bb{cur}:")).expect("block label");
            let end = (start + 1..mir.len()).find(|&i| mir[i].starts_with("bb") && mir[i].ends_with(':')).unwrap_or(mir.len());
            cur = mir[start..end].iter().rev().find_map(|l| l.strip_prefix("goto bb").and_then(|n| n.parse().ok())).unwrap_or_else(|| panic!("{name}: bb{cur} does not continue by goto toward the latch"));
        }
        assert_eq!(cur, latch_bb, "{name}: the post-RegionExit poll (bb{exit_bb}) reaches the latch poll (bb{latch_bb}) by unconditional jumps");
        let label = name.trim_end_matches(".bork");
        for (tag, pending, eager, (code, stdout), destroyed) in counts {
            let keep = match tag {
                "full" => Keep::All,
                "no-exit-poll" => Keep::Without(vec![exit_bb]),
                "no-latch-poll" => Keep::Without(vec![latch_bb]),
                "callee-only" => Keep::Only(vec![]),
                "only-exit" => Keep::Only(vec![exit_bb]),
                _ => Keep::Only(vec![latch_bb]),
            };
            let bin = build(name, keep, &format!("{label}-{tag}"));
            for (collector, polls) in [("pending", pending), ("eager", eager)] {
                let o = run(&bin, collector);
                assert_eq!((o.polls, o.collections, o.blocked), (polls, polls, 0), "{name} {tag} {collector}: polls");
                assert_eq!((o.code, o.stdout.as_str(), o.destroyed), (code, stdout, destroyed), "{name} {tag} {collector}");
            }
        }
        // Attribution (unrooted): `only-exit` and `only-latch` each reclaim the cycle (stdout 1, 2 arenas), `callee-only` does not (stdout 4).
        // The post-RegionExit poll is the FIRST poll of `main` after the root drop (no safepoint lies on bb2 -> loop header -> guard -> exit),
        // so in the full program it is the poll that collects; the latch poll is redundant for expiry (`no-latch-poll` is identical in outcome)
        // and only adds visits. Rooted: nothing is reclaimed before the end whichever polls run, the upgrade succeeds in all 4 guards.
    }
}

/// #448: exact attribution of the two pin-phase fixtures (`pin_phases` above is unchanged). Per fixture and collector: polls of the `full`,
/// `pinned-only` (main keeps only the pin-active latch poll) and `callee-only` (no poll of `main`) builds, and the observable outcome of each.
///
/// Why the subtraction `pinned-only - callee-only` is valid: the three builds share one MIR and differ only in which `bork_gc_poll` calls of
/// `main` survive in LLVM, so the callee polls (`make`, `watch`, `spin`) are the same code in all of them; `callee-only` and `pinned-only`
/// also end identically (same exit code, stdout, nothing destroyed, `blocked == 0`), so no later program path differs between them. The
/// event E1 that seeds Pending work is the root drop `ref_store_adaptive _3.0 .. none` (the last counted root of the cycle is released);
/// it precedes the pin-active latch poll, which is why the pending-driven run executes exactly 1 extra (collecting) poll there while EAGER
/// executes one per latch visit (3). The numbers are asserted, not inferred from totals.
#[test]
fn pin_phase_counts_are_exact_per_variant_and_mode() {
    // (fixture, [(collector, full, pinned-only, callee-only)])
    let table = [
        ("weak_pin_protects_cycle.bork", "pin-exact", [("pending", 7, 3, 2), ("eager", 13, 5, 2)]),
        ("weak_resurrected_then_released.bork", "resurrect-exact", [("pending", 7, 4, 3), ("eager", 17, 9, 6)]),
    ];
    for (name, label, rows) in table {
        let (_, latch_bb) = pin_phase_polls(name);
        let pinned = build(name, Keep::Only(vec![latch_bb]), &format!("{label}-pinned-only"));
        let base = build(name, Keep::Only(vec![]), &format!("{label}-callee-only"));
        let full = build(name, Keep::All, &format!("{label}-full"));
        for (collector, f, p, b) in rows {
            let (of, op, ob) = (run(&full, collector), run(&pinned, collector), run(&base, collector));
            assert_eq!((of.polls, op.polls, ob.polls), (f, p, b), "{name} {collector}: full / pinned-only / callee-only polls");
            assert_eq!((of.collections, op.collections, ob.collections), (f, p, b), "{name} {collector}: every executed poll collected");
            // Equivalent observable path and destruction outcome of the two controlled variants; the full build differs only after the release.
            assert_eq!((op.code, op.stdout.as_str(), op.destroyed, op.blocked), (ob.code, ob.stdout.as_str(), ob.destroyed, ob.blocked), "{name} {collector}");
            assert_eq!((op.code, op.stdout.as_str(), op.destroyed, op.blocked), (22, "2\n2\n", 0, 0), "{name} {collector}");
            assert_eq!((of.code, of.stdout.as_str(), of.destroyed, of.blocked), (20, "2\n0\n", 2, 0), "{name} {collector}");
        }
    }
}
