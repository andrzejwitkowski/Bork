//! #450: the eight adaptive `Ref<T>` shapes are really executable on the public path.
//!
//! The frontend/`codegen_gate` helpers alone are not proof: a shape can pass `check` and still fail monomorphization
//! (where `gate` returns an empty list), MIR building, the executable verifier, LLVM emission or the CLI. For every
//! shape this test requires, in order: successful frontend check, successful monomorphization, production executable
//! MIR, zero findings from `verify_executable_with`, successful `emit_module_from`, and a public `bork build` +
//! execution with its observed output/exit. `when` over adaptive `Ref<T>` (`MatchRef`) stays rejected by build and CLI.
#![cfg(feature = "codegen")]

use std::path::PathBuf;
use std::process::Command;

use bork::codegen::llvm::emit_module_from;
use bork::frontend::check;
use bork::mir::build::build_program;
use bork::mir::safepoint::verify_executable_with;
use bork::mir::Summaries;
use inkwell::context::Context;

fn bork() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_bork"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bork-adaptive-shapes").join(format!("{}-{}", std::process::id(), name));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

const LOCAL: &str = r#"class Node { id: i32 }
fun main(): i32 {
    val r: Ref<Node> = None
    if val x = r { return x.id }
    println(11)
    return 0
}
"#;

const PARAM: &str = r#"class Node { id: i32 }
fun idOf(r: Ref<Node>): i32 {
    if val x = r { return x.id }
    return 99
}
fun main(): i32 {
    val r: Ref<Node> = Node(5)
    println(idOf(r))
    println(idOf(None))
    return 0
}
"#;

const FIELD: &str = r#"class Node { id: i32 }
class Holder { r: Ref<Node> }
fun main(): i32 {
    val h = Holder(None)
    if val x = h.r { return x.id }
    println(3)
    return 0
}
"#;

const ENUM_PAYLOAD: &str = r#"class Node { id: i32 }
enum Slot { Empty, Held(node: Ref<Node>) }
fun main(): i32 {
    val e = Slot.Held(Node(4))
    when e {
        Slot.Held(_) => { println(4) }
        Slot.Empty => { println(0) }
    }
    return 0
}
"#;

const VEC_ELEMENT: &str = r#"class Node { id: i32 }
fun main(): i32 {
    var v = Vec::<Ref<Node>>()
    v.push(None)
    v.push(Node(6))
    println(v.len())
    return 0
}
"#;

const CLOSURE_CAPTURE: &str = r#"class Node { id: i32 }
fun main(): i32 {
    val r: Ref<Node> = Node(6)
    val f: () -> i32 = move (r) { -> r?.id ?: 0 }
    println(f())
    return 0
}
"#;

const GENERIC_INSTANCE: &str = r#"class Node { id: i32 }
class Box<T> { value: T }
fun lift<T>(a: ArenaRef<T>): Ref<T> {
    val r: Ref<T> = a
    return r
}
fun keep<T>(x: T): T { return x }
fun idOf(r: Ref<Node>): i32 {
    if val x = r { return x.id }
    return 0
}
fun main(): i32 {
    val n = Node(7)
    val a: ArenaRef<Node> = n
    val r: Ref<Node> = lift(a)
    val b = Box(r)
    val kept = keep(b)
    println(idOf(kept.value))
    return 0
}
"#;

const CONVERSION: &str = r#"class Node { id: i32 }
fun widen(a: ArenaRef<Node>): Ref<Node> {
    val r: Ref<Node> = a
    return r
}
fun narrow(r: Ref<Node>): ArenaRef<Node> {
    val a: ArenaRef<Node> = r
    return a
}
fun main(): i32 {
    val n = Node(8)
    val a: ArenaRef<Node> = n
    val r = widen(a)
    if val x = r { println(x.id) } else { println(0) }
    val back = narrow(r)
    if val y = back { println(y.id) } else { println(0) }
    return 0
}
"#;

const SHAPES: &[(&str, &str, &str)] = &[
    ("local", LOCAL, "11\n"),
    ("param", PARAM, "5\n99\n"),
    ("field", FIELD, "3\n"),
    ("enum_payload", ENUM_PAYLOAD, "4\n"),
    ("vec_element", VEC_ELEMENT, "2\n"),
    ("closure_capture", CLOSURE_CAPTURE, "6\n"),
    ("generic_instance", GENERIC_INSTANCE, "7\n"),
    ("conversion", CONVERSION, "8\n8\n"),
];

/// Full pipeline in process, then the public CLI build + run (no opt-in variable exists).
fn check_emit_and_run(name: &str, source: &str, want_stdout: &str) {
    let mut checked = check(source);
    assert!(checked.is_ok(), "{name}: frontend rejected: {:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap_or_else(|e| panic!("{name}: monomorphization failed: {e:?}"));
    let bodies = build_program(&mono, &checked.tcx).unwrap_or_else(|e| panic!("{name}: production executable MIR failed: {e:?}"));
    let sums = Summaries::of(&bodies, &checked.tcx);
    for body in &bodies {
        let findings = verify_executable_with(body, &checked.tcx, &sums);
        assert!(findings.is_empty(), "{name}: executable verifier findings in `{}`: {findings:?}", body.name);
    }
    let context = Context::create();
    emit_module_from(&context, &mono, &checked.tcx, None, bodies.into_iter().map(Ok).collect()).unwrap_or_else(|d| panic!("{name}: LLVM emission failed: {}", d.message));

    let path = scratch(&format!("{name}.bork"));
    std::fs::write(&path, source).unwrap();
    let bin = scratch(name);
    let built = Command::new(bork()).arg("build").arg("-o").arg(&bin).arg(&path).output().unwrap();
    assert!(built.status.success(), "{name}: public CLI build failed:\n{}", String::from_utf8_lossy(&built.stderr));
    let run = Command::new(&bin).env_remove("BORK_ADAPTIVE_GC").env_remove("BORK_ADAPTIVE_GC_EAGER").output().unwrap();
    assert_eq!(run.status.code(), Some(0), "{name}: exit {:?}\nstderr:\n{}", run.status.code(), String::from_utf8_lossy(&run.stderr));
    assert_eq!(String::from_utf8_lossy(&run.stdout), want_stdout, "{name}: observed output");
}

#[test]
fn all_eight_shapes_verify_emit_and_execute_publicly() {
    for (name, source, want_stdout) in SHAPES {
        check_emit_and_run(name, source, want_stdout);
    }
}

/// The review's negative twin: a cross-type `Clone` (the old planner-only lowering) cannot pass the executable gate or
/// LLVM emission, so the conversion at runtime must stay `Rehome`.
#[test]
fn cross_type_clone_is_rejected_by_executable_verifier_and_emission() {
    let source = "class Node { id: i32 }\nfun widen(a: ArenaRef<Node>): Ref<Node> { val r: Ref<Node> = a\n return r }\nfun main() { val n = Node(1)\n val a: ArenaRef<Node> = n\n val r = widen(a) }\n";
    let mut checked = check(source);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut checked.tcx, &report).expect("monomorphizes");
    let mut bodies = build_program(&mono, &checked.tcx).expect("clean MIR builds");
    let mut flipped = 0;
    for stmt in bodies.iter_mut().filter(|b| b.name == "widen").flat_map(|b| b.blocks.iter_mut()).flat_map(|k| k.stmts.iter_mut()) {
        if let bork::mir::StmtKind::Ref(bork::mir::RefOp::Rehome { dst, value, .. }) = &stmt.kind {
            stmt.kind = bork::mir::StmtKind::Ref(bork::mir::RefOp::Clone { dst: dst.clone(), src: value.clone() });
            flipped += 1;
        }
    }
    assert!(flipped >= 1, "widen must contain at least one conversion");
    let sums = Summaries::of(&bodies, &checked.tcx);
    let widen = bodies.iter().find(|b| b.name == "widen").expect("widen");
    let findings = verify_executable_with(widen, &checked.tcx, &sums);
    assert!(
        findings.iter().any(|f| f.message.contains("different reference types") && f.message.contains("only a Rehome converts")),
        "cross-type Clone must be rejected by the executable verifier: {findings:?}"
    );
    let context = Context::create();
    let err = emit_module_from(&context, &mono, &checked.tcx, None, bodies.into_iter().map(Ok).collect()).expect_err("emission must reject invalid MIR");
    assert!(err.message.contains("internal error: invalid MIR"), "{}", err.message);
}

#[test]
fn match_ref_stays_rejected_for_adaptive_ref() {
    let source = "class Node { id: i32 }\nfun main(): i32 {\n    val r: Ref<Node> = None\n    when r {\n        None => { return 0 }\n        Some(x) => { return x.id }\n    }\n}\n";
    let mut checked = check(source);
    assert!(checked.is_ok(), "the front end accepts the program: {:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut checked.tcx, &report).expect("monomorphizes");
    let err = build_program(&mono, &checked.tcx).expect_err("`when` over adaptive Ref<T> stays rejected");
    assert!(format!("{err:?}").contains("MatchRef"), "{err:?}");

    let path = scratch("match_ref.bork");
    std::fs::write(&path, source).unwrap();
    let bin = scratch("match_ref");
    let built = Command::new(bork()).arg("build").arg("-o").arg(&bin).arg(&path).output().unwrap();
    assert!(!built.status.success(), "public build must reject `when` over adaptive Ref<T>");
    assert!(String::from_utf8_lossy(&built.stderr).contains("`when` over a `ArenaRef`"), "{}", String::from_utf8_lossy(&built.stderr));
}
