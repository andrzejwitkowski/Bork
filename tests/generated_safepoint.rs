//! Generated-safepoint integration (#438 review r4888717628): the backward gate is opened through the
//! runtime ABI (`bork_arena_root_strong_if_dynamic` on a hidden backward lease) and the poll counts come
//! from LLVM-generated `CollectionSafepoint` lowering in a real linked executable, not from a hand-written
//! `safepoint()` replica. `Capability::AdaptiveRef` stays gated: the harness program uses no adaptive `Ref`;
//! it loops calling a helper so the MIR contains entry, backedge and return polls.
#![cfg(feature = "codegen")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use bork::codegen::llvm::{build_bodies, emit_module_from, write_object};
use bork::frontend::check;
use inkwell::context::Context;
use inkwell::values::AsValueRef;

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

    let object = dir.join("prog.o");
    write_object(&module, &object).expect("write object");
    object
}

fn link(dir: &Path, object: &Path) -> PathBuf {
    let bin = dir.join("prog");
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

    // EAGER: after the gate opens, every generated safepoint reaches the poll (>= entry + 3 backedges +
    // return across main/bump), and the gate is reported open.
    let (code, err) = run(&bin, true);
    assert_eq!(code, 6, "program result 3 iterations: total=1,3,6\n{err}");
    let (eager_polls, eager_gate, _) = gc_stats(&err);
    assert_eq!(eager_gate, 1, "the ABI opener must open the backward gate\n{err}");
    assert!(eager_polls >= 5, "EAGER must poll at entry/backedges/return of generated code, got polls={eager_polls}\n{err}");

    // Normal (non-EAGER): the flag is up only while pending work exists. The program itself produces no
    // counted decrement after the gate flip, so generated safepoints poll at most a bounded number of
    // times and never with EAGER's every-safepoint cadence.
    let (code, err) = run(&bin, false);
    assert_eq!(code, 6, "{err}");
    let (normal_polls, normal_gate, _) = gc_stats(&err);
    assert_eq!(normal_gate, 1, "gate opens in both modes\n{err}");
    assert!(
        normal_polls < eager_polls,
        "non-EAGER pending-driven polls ({normal_polls}) must be fewer than EAGER polls ({eager_polls})\n{err}"
    );
}
