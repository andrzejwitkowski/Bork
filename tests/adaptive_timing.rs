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

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bork-adaptive-timing");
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

/// The pin of the upgraded witness spans the root drop and the latch polls of its loop (bb11), is released at `region_exit r3`
/// (bb12), and only then do the later polls run.
#[test]
fn mir_orders_root_drop_pin_latch_poll_and_release() {
    let mir = main_mir("weak_resurrected_then_released.bork");
    let pin = at(&mir, "observation_register current _21", 0);
    let drop_root = at(&mir, "ref_store_adaptive _3.0 owner=object_arena(_3) none", pin);
    assert!(!mir[pin..drop_root].iter().any(|l| l == "collection_safepoint"), "no poll between the pin and the root drop");
    let latch = at(&mir, "collection_safepoint", drop_root);
    let use_after = at(&mir, "_14 = copy _22.0", latch);
    let release = at(&mir, "region_exit r3", use_after);
    let post_release_poll = at(&mir, "collection_safepoint", release);
    assert!(drop_root < latch && latch < use_after && use_after < release && release < post_release_poll);
    assert!(mir[drop_root..latch].iter().any(|l| l.starts_with("goto bb")), "the first poll after the root drop is a loop latch");
    assert_eq!(mir[latch + 1], "goto bb9", "the latch jumps back to the loop header");
    assert_eq!(safepoint_blocks(&mir).iter().filter(|&&b| b == 11).count(), 1, "bb11 is the pin loop's latch");
}

/// One program per phase through emission-level mutation: keeping only the pin-active latch poll proves a REAL collection ran
/// while the pin was held (collections>0, nothing destroyed, the object is still read through the pin); the unmutated program
/// proves the collection after the release reclaims it. Observed (not instrumented): the pending-driven run also polls at every
/// latch visit (3), not once: the RFC counts the drops of a collection itself as E1 events, so a collection that keeps a pinned
/// cycle alive re-seeds the next batch. A pending flag is NOT implied by a reached safepoint: Off and a gate-closed run never poll.
#[test]
fn a_collection_runs_while_the_pin_is_held_and_another_after_the_release() {
    let pinned = build("weak_resurrected_then_released.bork", Keep::Only(vec![11]), "resurrect-pinned-only");
    let full = build("weak_resurrected_then_released.bork", Keep::All, "resurrect-full");
    // EAGER also polls the return of the callees `make` and `watch` (2); only `main` is mutated.
    for (collector, collections) in [("pending", 3), ("eager", 5)] {
        let o = run(&pinned, collector);
        assert_eq!((o.code, o.stdout.as_str()), (22, "2\n2\n"), "{collector}: the pinned object stays readable and alive");
        assert_eq!((o.blocked, o.collections, o.destroyed), (0, collections, 0), "{collector}: a real collection with the pin active destroys nothing, blocked=0");
        assert_eq!(o.polls, collections, "{collector}: every executed poll collected; main keeps only the 3 pin-active latch polls");
        let f = run(&full, collector);
        assert_eq!((f.code, f.stdout.as_str(), f.blocked, f.destroyed), (20, "2\n0\n", 0, 2), "{collector}: after the release the cycle is reclaimed");
        assert!(f.collections > o.collections, "{collector}: collections after the release come on top");
    }
    let off = run(&full, "off");
    assert_eq!((off.code, off.polls, off.collections), (22, 0, 0), "Off never polls and retains the cycle");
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
    // Pending polls 4 and 4: the same count, different places (the work-driven polls move to the end); only EAGER's count is exact.
    let (fe, me) = (run(&full, "eager"), run(&mutant, "eager"));
    assert_eq!(fe.polls - me.polls, 4, "EAGER: exactly the 4 latch visits are lost");
}
