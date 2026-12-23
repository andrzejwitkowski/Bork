//! Generated-safepoint integration (#438 review r4888717628): the backward gate is opened through the
//! runtime ABI (`bork_arena_root_strong_if_dynamic` on a hidden backward lease) and the poll counts come
//! from LLVM-generated `CollectionSafepoint` lowering in a real linked executable, not from a hand-written
//! `safepoint()` replica. The harness program uses no adaptive `Ref`; adaptive programs are covered by tests/adaptive_refs.rs.
//! It loops calling a helper so the MIR contains entry, backedge and return polls.
#![cfg(feature = "codegen")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use bork::codegen::llvm::{build_bodies, emit_module_from, write_object};
use bork::frontend::check;
use inkwell::context::Context;
use inkwell::values::{AnyValue, AsValueRef, CallSiteValue};

const SOURCE: &str = "fun bump(n: i32): i32 { return n + 1 }\n\
fun main(): i32 {\n    var i = 0\n    var total = 0\n    while (i < 3) {\n        total = bump(total) + i\n        i = i + 1\n    }\n    return total\n}\n";

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Emit `SOURCE`, then append a harness `main` wrapper module that opens the gate via the ABI and calls the
/// program's `main`? The generated symbol is `main` itself. Instead, emit the program as-is and, before
/// running, call the ABI opener from a tiny C driver linked with the same object? Simpler and still honest:
/// rename the generated `main` to `bork_prog_main`, then append a harness `main` in LLVM IR that opens the
/// gate and calls it. The gate opening uses the runtime ABI, the safepoints are the generated ones.
fn build_harness(dir: &Path) -> PathBuf {
    build_harness_variant(dir, false)
}

/// `mutate_latch` (mutation check only): erase the generated `bork_gc_poll_tracked` call in the loop-latch block
/// (`bb3`, the block whose terminator jumps back to the loop header) after MIR verification and lowering.
/// MIR placement stays valid; only the LLVM emission loses the backedge poll.
fn build_harness_variant(dir: &Path, mutate_latch: bool) -> PathBuf {
    let checked = check(SOURCE);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.as_ref().unwrap(), checked.report.as_ref().unwrap());
    let mut tcx = checked.tcx.clone();
    let mono = bork::mono::monomorphize(hir, &mut tcx, report).expect("monomorphizes");
    let bodies = build_bodies(&mono, &tcx).expect("builds");
    let context = Context::create();
    let module = emit_module_from(&context, &mono, &tcx, None, bodies).expect("emit");
    let prog_main = module.get_function("main").expect("generated main");
    prog_main.set_linkage(inkwell::module::Linkage::Private);
    {
        use std::ffi::CString;
        let c_name = CString::new("bork_prog_main").unwrap();
        unsafe {
            inkwell::llvm_sys::core::LLVMSetValueName2(
                prog_main.as_value_ref(),
                c_name.as_ptr(),
                c_name.as_bytes().len(),
            );
        }
    }

    // Harness `main`: open the backward gate through the ABI (hidden backward lease from a newer dynamic
    // arena to an older one), then run the generated program. Arenas: a = create_dynamic(null,0) is older,
    // b = create_dynamic(null,0) newer; root_strong_if_dynamic(b, a) is a counted backward lease.
    let builder = context.create_builder();
    let i32t = context.i32_type();
    let ptr = context.ptr_type(inkwell::AddressSpace::default());
    let create = module.add_function(
        "bork_arena_create_dynamic",
        ptr.fn_type(&[ptr.into(), context.i8_type().into()], false),
        None,
    );
    let root = module.add_function(
        "bork_arena_root_strong_if_dynamic",
        context.void_type().fn_type(&[ptr.into(), ptr.into()], false),
        None,
    );
    let null = ptr.const_null();
    let zero8 = context.i8_type().const_zero();
    let ty = i32t.fn_type(&[], false);
    let harness = module.add_function("main", ty, None);
    let entry = context.append_basic_block(harness, "entry");
    builder.position_at_end(entry);
    let a = builder
        .build_call(create, &[null.into(), zero8.into()], "a")
        .expect("create a")
        .try_as_basic_value()
        .expect_basic("create a returns arena")
        .into_pointer_value();
    let b = builder
        .build_call(create, &[null.into(), zero8.into()], "b")
        .expect("create b")
        .try_as_basic_value()
        .expect_basic("create b returns arena")
        .into_pointer_value();
    builder.build_call(root, &[b.into(), a.into()], "gate").expect("open gate");
    let r = builder
        .build_call(prog_main, &[], "r")
        .expect("call generated main")
        .try_as_basic_value()
        .expect_basic("generated main returns i32")
        .into_int_value();
    builder.build_return(Some(&r)).expect("return");

    if mutate_latch {
        // Mutation (r4890487055): erase only the LLVM `bork_gc_poll_tracked` call emitted for the loop-latch
        // safepoint. MIR placement/verification already passed in emit_module_from; only emission loses
        // the backedge poll. CollectionSafepoint lowering splits each safepoint into a guard block in the
        // home block plus a `gc.poll` block holding the call, so the latch poll lives in `gc.poll11`
        // (preds = %bb3), not in bb3 itself. Find it structurally: the poll block whose sole predecessor
        // is bb3 (it branches to gc.done12, which branches back to the header bb1).
        let blocks = prog_main.get_basic_blocks();
        fn polls_in<'c>(bb: inkwell::basic_block::BasicBlock<'c>) -> Vec<inkwell::values::InstructionValue<'c>> {
            bb.get_instructions()
                .filter(|i| {
                    CallSiteValue::try_from(*i)
                        .ok()
                        .and_then(|c| c.get_called_fn_value())
                        .is_some_and(|f| f.get_name().to_bytes() == b"bork_gc_poll_tracked")
                })
                .collect()
        }
        let dump: Vec<String> = blocks
            .iter()
            .map(|b| format!("{}: polls={}", b.get_name().to_string_lossy(), polls_in(*b).len()))
            .collect();
        // Predecessor relation from terminator text of every block.
        let term_text: Vec<String> = blocks
            .iter()
            .map(|b| b.get_terminator().map(|t| t.print_to_string().to_string()).unwrap_or_default())
            .collect();
        let names: Vec<String> = blocks.iter().map(|b| b.get_name().to_string_lossy().into_owned()).collect();
        let latch_idx = names.iter().position(|n| n == "bb3").expect(&format!("bb3 not found; {dump:?}"));
        let latch_term = &term_text[latch_idx];
        // bb3's terminator is `br i1 %gc.is_pending10, label %gc.poll11, label %gc.done12`: the poll
        // successor is the label mentioned that is not a `gc.done` block. (Matching by bare name prefix
        // also matches gc.poll inside gc.poll11/gc.poll16, hence the explicit gc.done exclusion.)
        let latch_poll = blocks
            .iter()
            .copied()
            .find(|b| {
                if polls_in(*b).is_empty() { return false; }
                let name = b.get_name().to_string_lossy().into_owned();
                // Exact label mentions only: `%gc.poll11,` / `%gc.poll11 ` — a bare prefix match would
                // also hit `gc.poll` inside `gc.poll11`/`gc.poll16`. Require the character after the
                // name to be a label terminator (comma, space-in-list, `]`, newline/end).
                let needle = format!("%{name}");
                latch_term.match_indices(&needle).any(|(i, _)| {
                    let after = latch_term[i + needle.len()..].chars().next();
                    matches!(after, Some(',') | Some(' ') | Some(']') | Some('\n') | None)
                })
            })
            .expect(&format!("gc.poll successor of bb3 not found; blocks:\n{} latch_term={latch_term:?}", dump.join("\n")));
        let polls = polls_in(latch_poll);
        assert_eq!(polls.len(), 1, "expected exactly one latch poll, got {} in {}\n{}", polls.len(), latch_poll.get_name().to_string_lossy(), dump.join("\n"));
        for p in polls {
            p.erase_from_basic_block();
        }
        module.verify().expect("module still verifies without the latch poll");
    }

    let object = dir.join(if mutate_latch { "prog-mutant.o" } else { "prog.o" });
    write_object(&module, &object).expect("write object");
    object
}

fn link(dir: &Path, object: &Path) -> PathBuf {
    let bin = dir.join(if object.file_name().is_some_and(|n| n.to_string_lossy().contains("mutant")) { "prog-mutant" } else { "prog" });
    // Reuse the production linker (runtime archive chosen by BORK_RUNTIME_LIB, set by build.rs).
    bork::codegen::link_executable(object, &bin).expect("link harness");
    bin
}

fn run(bin: &Path, eager: bool) -> (i32, String) {
    let mut cmd = Command::new(bin);
    cmd.env_remove("BORK_ADAPTIVE_GC").env_remove("BORK_ADAPTIVE_GC_EAGER");
    cmd.env("BORK_ADAPTIVE_GC", "tracing");
    if eager {
        cmd.env("BORK_ADAPTIVE_GC_EAGER", "1");
    } else {
        cmd.env("BORK_ADAPTIVE_GC_EAGER", "0");
    }
    cmd.env("BORK_ARENA_STATS", "1");
    let out = cmd.output().expect("run harness");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).into_owned())
}

fn gc_stats(stderr: &str) -> (u64, u64, u64) {
    let line = stderr
        .lines()
        .find(|l| l.starts_with("bork gc stats:"))
        .expect("harness must print gc stats (it reaches teardown)");
    let field = |name: &str| -> u64 {
        line.split_whitespace()
            .filter_map(|kv| kv.strip_prefix(name).and_then(|rest| rest.strip_prefix('=')))
            .next()
            .unwrap_or_else(|| panic!("gc stats missing `{name}`: {line}"))
            .parse()
            .unwrap_or_else(|e| panic!("gc stats `{name}`: {e}: {line}"))
    };
    (field("polls"), field("backward_seen"), field("collections"))
}

#[test]
fn generated_safepoints_poll_under_eager_and_stay_pending_driven_without_it() {
    let dir = scratch("generated_safepoint_harness");
    let object = build_harness(&dir);
    let bin = link(&dir, &object);
    assert_exact_counts(&bin);
}

/// Exact executed-safepoint derivation for `SOURCE` (MIR in header: main bb0 entry, bb3 latch->bb1,
/// bb4 region-exit+return; bump bb0 region-exit+return). Loop runs 3 iterations.
///
/// EAGER (gate open before the program runs, flag forced 1): every generated safepoint polls once when
/// reached, and each such poll does a full collection pass (`collections == polls`, nothing destroyed).
///   main: entry bb0 ×1, latch bb3 ×3, return bb4 ×1   = 5
///   bump: return ×3 (one per call)                     = 3
///   total = 8. Removing the latch poll (mutation below) drops exactly the 3 latch executions -> 5.
///
/// Normal pending-driven (EAGER=0): opening the gate through the ABI seeds one work batch (E3), the flag
/// is up until the first poll consumes it. The program itself creates no counted decrement afterwards
/// (pure scalars), so exactly the first reached safepoint polls: main entry bb0 ×1. Total = 1. The latch
/// poll is never reached with the flag up in this mode, which is exactly why EAGER is the latch proof.
fn assert_exact_counts(bin: &Path) {
    let (code, err) = run(bin, true);
    assert_eq!(code, 6, "program result 3 iterations: total=1,3,6\n{err}");
    let (eager_polls, eager_gate, eager_collections) = gc_stats(&err);
    assert_eq!(eager_gate, 1, "the ABI opener must open the backward gate\n{err}");
    assert_eq!(eager_polls, 8, "EAGER exact count: main entry 1 + latch 3 + main return 1 + bump returns 3 = 8\n{err}");
    assert_eq!(eager_collections, eager_polls, "every EAGER poll reaches the collector pipeline\n{err}");

    let (code, err) = run(bin, false);
    assert_eq!(code, 6, "{err}");
    let (normal_polls, normal_gate, normal_collections) = gc_stats(&err);
    assert_eq!(normal_gate, 1, "gate opens in both modes\n{err}");
    assert_eq!(normal_polls, 1, "non-EAGER: only the E3-seeded batch polls, at main entry\n{err}");
    assert_eq!(normal_collections, 1, "{err}");
}

#[test]
fn removing_the_latch_poll_lowers_the_eager_count_by_exactly_the_backedges() {
    // Mutation check (r4890487055): erase only the LLVM `bork_gc_poll_tracked` call in the latch block bb3.
    // MIR placement/verification are untouched (emit_module_from already passed); the exact EAGER
    // assertion must now fail by exactly 3 (one per loop iteration), while program output is unchanged.
    let dir = scratch("generated_safepoint_mutant");
    let object = build_harness_variant(&dir, true);
    let bin = link(&dir, &object);
    let (code, err) = run(&bin, true);
    assert_eq!(code, 6, "mutation must not change program semantics\n{err}");
    let (mutant_polls, mutant_gate, _) = gc_stats(&err);
    assert_eq!(mutant_gate, 1);
    assert_eq!(mutant_polls, 5, "without the latch poll: 8 - 3 backedges = 5 (entry 1 + main return 1 + bump returns 3)\n{err}");
    assert_ne!(mutant_polls, 8, "the exact-count assertion would catch a missing latch poll");
}
