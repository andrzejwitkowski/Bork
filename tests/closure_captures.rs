#![cfg(feature = "codegen")]

//! #558 (M2): per-variable capture modes (`ByValue`, `ByAddress`, `InPlace`), mixed
//! closures, `INV-2.1`–`INV-2.9`, lease accounting, and LLVM IR checks.

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn scratch_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("closure_captures_{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn build_and_run(name: &str, source: &str) -> i32 {
    build_and_run_with(name, source, &[])
}

fn build_and_run_with(name: &str, source: &str, extra_args: &[&str]) -> i32 {
    let dir = scratch_dir(name);
    let input = dir.join("main.bork");
    let output = dir.join("main");
    fs::write(&input, source).unwrap();
    let build = Command::new(env!("CARGO_BIN_EXE_bork"))
        .arg("build")
        .args(extra_args)
        .arg("-o")
        .arg(&output)
        .arg(&input)
        .output()
        .unwrap();
    assert_eq!(
        build.status.code(),
        Some(0),
        "build failed for {name}:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&output).output().unwrap();
    assert!(
        run.status.code().is_some(),
        "program aborted for {name}:\nstderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    run.status.code().unwrap()
}

fn build_fails(name: &str, source: &str) -> String {
    let dir = scratch_dir(name);
    let input = dir.join("main.bork");
    let output = dir.join("main");
    fs::write(&input, source).unwrap();
    let build = Command::new(env!("CARGO_BIN_EXE_bork"))
        .arg("build")
        .arg("-o")
        .arg(&output)
        .arg(&input)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&build.stderr).to_string();
    assert_eq!(build.status.code(), Some(1), "expected refusal for {name}, got {:?}:\n{stderr}", build.status.code());
    assert!(!stderr.contains("internal error"), "compiler crashed for {name}:\n{stderr}");
    assert!(!stderr.trim().is_empty(), "empty diagnostic for {name}");
    stderr
}

fn emit_ir(source: &str) -> String {
    let mut checked = bork::frontend::check(source);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut checked.tcx, &report).expect("mono");
    let context = inkwell::context::Context::create();
    let module = bork::codegen::llvm::emit_module(&context, &mono, &checked.tcx).expect("llvm emit");
    module.verify().unwrap();
    module.print_to_string().to_string()
}

#[test]
fn issue_558_write_and_move_keeps_the_write() {
    let src = r#"
class Node { id: i32 }
fun take(n: Node): i32 { return n.id }
fun once<F: FnOnce() -> i32>(h: F): i32 { return h() }
fun main(): i32 {
    var sum = 0
    val n = Node(2)
    val r = once() { ->
        sum = sum + 5
        take(move n)
    }
    return sum * 10 + r
}
"#;
    assert_eq!(build_and_run("issue_558_write_and_move", src), 52);
}

#[test]
fn issue_558_write_and_call_fnonce_param_keeps_the_write() {
    let src = r#"
fun once<F: FnOnce() -> i32>(h: F): i32 { return h() }
fun go(on: FnOnce(i32) -> i32): i32 {
    var sum = 0
    val r = once({ ->
        sum = sum + 5
        on(1)
    })
    return sum * 10 + r
}
fun main(): i32 {
    return go({ x -> x })
}
"#;
    assert_eq!(build_and_run("issue_558_fnonce_param", src), 51);
}

#[test]
fn mixed_read_write_move_i32_and_object() {
    let src = r#"
class Node { id: i32 }
fun take(n: Node): i32 { return n.id }
fun once<F: FnOnce() -> i32>(h: F): i32 { return h() }
fun main(): i32 {
    var a = 10
    var b = 1
    val c = Node(5)
    val f = { ->
        b = b + a
        take(move c)
    }
    a = 99
    val r = once(move f)
    return b * 10 + r
}
"#;
    // `a` is read-only -> ByValue snapshot (10), `b` is written -> ByAddress (1 + 10 = 11), `c` is moved -> InPlace (5).
    assert_eq!(build_and_run("mixed_rwm_i32", src), 115);
}

#[test]
fn mixed_read_write_move_string_vec_array_and_refs() {
    let src = r#"
class Node { id: i32 }
fun eatRef(r: ArenaRef<Node>): i32 {
    return if val x = r { x.id } else { 0 }
}
fun eatAdap(r: Ref<Node>): i32 {
    return if val x = r { x.id } else { 0 }
}
fun once<F: FnOnce() -> i32>(h: F): i32 { return h() }
fun main(): i32 {
    val s = "hi"
    var arr = [1, 2]
    var v = Vec::<i32>()
    v.push(3)
    var n = 0
    val o = Node(4)
    val a: ArenaRef<Node> = o
    val g: Ref<Node> = o
    val r = once({ ->
        val d = if (s == "hi") { 2 } else { 0 }
        arr[0] = d
        v.push(7)
        n = n + 1
        eatRef(move a) + eatAdap(move g)
    })
    return n * 100 + arr[0] * 10 + v.len() + r
}
"#;
    // n=1, arr[0]=2, v.len()=2, r=4+4=8 => 100 + 20 + 2 + 8 = 130
    assert_eq!(build_and_run("mixed_rwm_all_types", src), 130);
}

#[test]
fn variable_both_modified_and_moved_is_in_place() {
    let src = r#"
class Node { id: i32 }
fun eatRef(r: ArenaRef<Node>): i32 { return r?.id ?: 0 }
fun once<F: FnOnce() -> i32>(h: F): i32 { return h() }
fun main(): i32 {
    val n1 = Node(3)
    val n2 = Node(7)
    val m: ArenaRef<Node> = n2
    var x: ArenaRef<Node> = n1
    val r = once({ ->
        x = m
        eatRef(move x)
    })
    return r
}
"#;
    assert_eq!(build_and_run("modified_and_moved", src), 7);
}

#[test]
fn pure_fnmut_keeps_read_only_sibling_by_address_d1() {
    let src = r#"
fun call<F: FnMut() -> i32>(f: F): i32 { return f() }
fun main(): i32 {
    var x = 1
    var y = 0
    val f = { ->
        y = y + x
        y
    }
    x = 7
    val r = call(move f)
    return y * 10 + r
}
"#;
    // D1: in a plain FnMut closure, read-only sibling `x` remains ByAddress and sees `x = 7`.
    assert_eq!(build_and_run("fnmut_d1_read_only_by_address", src), 77);
}

#[test]
fn mixed_fnonce_never_called_and_called_releases_ref_once() {
    let src = r#"
class Node { id: i32 }
fun eat(r: ArenaRef<Node>): i32 { return r?.id ?: 0 }
fun once<F: FnOnce() -> i32>(f: F): i32 { return f() }
fun never<F: FnOnce() -> i32>(f: F): i32 { return 1 }
fun main(): i32 {
    val n = Node(6)
    val r: ArenaRef<Node> = n
    val s0 = strongCount(r)
    val w0 = weakCount(r)
    var hit = 0
    {
        val a: ArenaRef<Node> = n
        val r1 = once({ ->
            hit = hit + 2
            eat(move a)
        })
        val b: ArenaRef<Node> = n
        val r2 = never({ ->
            hit = hit + 10
            eat(move b)
        })
        hit = hit + r1 + r2
    }
    if (weakCount(r) != w0) { return 90 }
    if (strongCount(r) != s0) { return 91 }
    return hit
}
"#;
    // hit = 2 + 6 + 1 = 9
    assert_eq!(build_and_run("mixed_fnonce_ref_lifecycle", src), 9);
}

#[test]
fn inv_2_8_mixed_env_registers_ref_drop_without_copy_glue() {
    let src = r#"
class Node { id: i32 }
fun eat(r: ArenaRef<Node>): i32 { return r?.id ?: 0 }
fun once<F: FnOnce() -> i32>(f: F): i32 { return f() }
fun main(): i32 {
    val n = Node(5)
    var sum = 0
    val a: ArenaRef<Node> = n
    return once({ ->
        sum = sum + 1
        eat(move a)
    }) + sum
}
"#;
    let ir = emit_ir(src);
    let main_start = ir.find("define i32 @main(").expect("main function in IR");
    let main_ir = &ir[main_start..];
    let main_end = main_ir.find("\n}\n").expect("end of main");
    let main_body = &main_ir[..main_end];
    // Environment holds ByAddress `sum`, so copy glue must not be emitted or attached for `main$closure0`.
    assert!(!ir.contains("bork.closure.copy.main$closure0"), "ByAddress env must not have copy glue:\n{ir}");
    // INV-2.8: omitting copy glue must NOT omit registering the drop for the closure environment's InPlace `ArenaRef` slot (`%env.field`).
    let registered_env_slot = main_body
        .lines()
        .any(|l| l.contains("@bork_arena_register_ref_drop") && l.contains("%env.field"));
    assert!(registered_env_slot, "missing ref_register_drop for closure %env.field in mixed env:\n{main_body}");
}

#[test]
fn nested_and_container_managed_values_in_mixed_fnonce() {
    let src = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
enum Maybe { Empty, Full(r: ArenaRef<Node>) }
fun takeBox(b: Box): i32 { return b.r?.id ?: 0 }
fun takeMaybe(m: Maybe): i32 {
    return when (m) {
        Maybe.Full(r) => { r?.id ?: 0 }
        Maybe.Empty => { 0 }
    }
}
fun takeVec(v: Vec<ArenaRef<Node>>): i32 {
    val item: ArenaRef<Node> = v.get(0)
    return if val x = item { x.id } else { 0 }
}
fun takeOpt(o: Option<ArenaRef<Node>>): i32 {
    return when (o) {
        Some(r) => { r?.id ?: 0 }
        None => { 0 }
    }
}
fun once<F: FnOnce() -> i32>(f: F): i32 { return f() }
fun main(): i32 {
    val n = Node(2)
    val base: ArenaRef<Node> = n
    val s0 = strongCount(base)
    val w0 = weakCount(base)
    var writes = 0
    {
        val b = Box(n)
        val m = Maybe.Full(n)
        var v = Vec::<ArenaRef<Node>>()
        v.push(n)
        val o: Option<ArenaRef<Node>> = Option.Some(base)
        val got = once({ ->
            writes = writes + 1
            takeBox(move b) + takeMaybe(move m) + takeVec(move v) + takeOpt(move o)
        })
        if (got != 8) { return 80 }
    }
    if (weakCount(base) != w0) { return 90 }
    if (strongCount(base) != s0) { return 91 }
    return writes * 10 + 8
}
"#;
    assert_eq!(build_and_run("nested_container_managed", src), 18);
}

#[test]
fn nested_closure_and_branches_and_early_return_and_loops() {
    let src = r#"
class Node { id: i32 }
fun take(n: Node): i32 { return n.id }
fun once<F: FnOnce() -> i32>(f: F): i32 { return f() }
fun helper(flag: bool): i32 {
    var acc = 1
    val n = Node(4)
    if (!flag) { return 3 }
    val inner = { ->
        acc = acc + 2
        acc
    }
    val r = once({ ->
        val x = inner()
        x + take(move n)
    })
    var i = 0
    while (i < 2) {
        var step = 0
        val k = Node(1)
        once({ ->
            step = step + 1
            take(move k)
        })
        acc = acc + step
        i = i + 1
    }
    return acc * 10 + r
}
fun main(): i32 {
    val a = helper(false)
    val b = helper(true)
    return a + b
}
"#;
    // a=3; b: acc becomes 3, r=3+4=7, loop adds 2 -> acc=5 -> 57; total = 60
    assert_eq!(build_and_run("nested_branches_early_return_loops", src), 60);
}

#[test]
fn inv_2_9_generic_mixed_closure_monomorphized() {
    let src = r#"
class Node { id: i32 }
fun take<T>(x: T): i32 { return 1 }
fun once<F: FnOnce() -> i32>(f: F): i32 { return f() }
fun run<T>(x: T): i32 {
    var seen = 0
    val r = once({ ->
        seen = seen + 5
        take(move x)
    })
    return seen * 10 + r
}
fun main(): i32 {
    val a = run(10)
    val b = run(Node(2))
    val n = Node(3)
    val c: ArenaRef<Node> = n
    val d = run(move c)
    return if (a == 51 && b == 51 && d == 51) { 51 } else { 99 }
}
"#;
    assert_eq!(build_and_run("inv_2_9_generic_mixed_closure", src), 51);
}

#[test]
fn by_address_fnonce_cannot_escape() {
    let ret = r#"
class Node { id: i32 }
fun take(n: Node): i32 { return n.id }
fun make(): FnOnce() -> i32 {
    var b = 0
    val n = Node(1)
    return { ->
        b = b + 1
        take(move n)
    }
}
fun main(): i32 { return 0 }
"#;
    assert!(build_fails("escape_return", ret).contains("borrows its captures"));

    let var_store = r#"
class Node { id: i32 }
fun take(n: Node): i32 { return n.id }
fun main(): i32 {
    var b = 0
    val n = Node(1)
    var keep = { ->
        b = b + 1
        take(move n)
    }
    return 0
}
"#;
    assert!(build_fails("escape_var", var_store).contains("borrows its captures"));
}

#[test]
fn check_closure_borrows_allows_read_only_ref_sibling_but_rejects_mutated() {
    let ok = r#"
class Node { id: i32 }
fun take(n: Node): i32 { return n.id }
fun call(r: &Node, f: FnOnce() -> i32): i32 { return r.id + f() }
fun main(): i32 {
    val a = Node(3)
    var b = 1
    val c = Node(2)
    val r = call(&a, { ->
        b = b + a.id
        take(move c)
    })
    return b * 10 + r
}
"#;
    // `a` is ByValue (read-only), so borrowing `&a` alongside the closure does not alias a write.
    assert_eq!(build_and_run("check_closure_borrows_ok", ok), 45);

    let bad = r#"
class Node { id: i32 }
fun take(n: Node): i32 { return n.id }
fun call(r: &Node, f: FnOnce() -> i32): i32 { return r.id + f() }
fun main(): i32 {
    var b = Node(1)
    val c = Node(2)
    return call(&b, { ->
        b = Node(2)
        take(move c)
    })
}
"#;
    assert!(build_fails("check_closure_borrows_bad", bad).contains("borrows"));
}

fn verify_mutated(source: &str, edit: impl FnOnce(&mut [bork::mir::Body])) -> Vec<String> {
    let mut checked = bork::frontend::check(source);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut checked.tcx, &report).expect("mono");
    let mut bodies = bork::mir::build::build_program(&mono, &checked.tcx).expect("mir build");
    edit(&mut bodies);
    let sums = bork::mir::Summaries::of(&bodies, &checked.tcx);
    bodies
        .iter()
        .flat_map(|b| bork::mir::verify::verify_with(b, &checked.tcx, &sums).into_iter().map(move |e| format!("fn {}: {e}", b.name)))
        .collect()
}

fn mixed_ref_src() -> &'static str {
    r#"
class Node { id: i32 }
fun eat(r: ArenaRef<Node>): i32 { return r?.id ?: 0 }
fun once<F: FnOnce() -> i32>(f: F): i32 { return f() }
fun main(): i32 {
    val n = Node(5)
    var sum = 0
    val a: ArenaRef<Node> = n
    return once({ ->
        sum = sum + 1
        eat(move a)
    }) + sum
}
"#
}

#[test]
fn mir_verifier_rejects_mutated_closure_capture_invariants() {
    use bork::hir::CaptureMode;
    use bork::mir::{Operand, Rvalue, StmtKind};

    let src = mixed_ref_src();
    // Clean baseline verifies with zero errors.
    assert_eq!(verify_mutated(src, |_| {}), Vec::<String>::new());

    // 1. Own (InPlace) changed to ByAddress (both caller & callee).
    let e1 = verify_mutated(src, |bodies| {
        for b in bodies.iter_mut() {
            for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                if let StmtKind::Assign(_, Rvalue::Closure { modes, .. }) = &mut s.kind {
                    if let Some(i) = modes.iter().position(|m| *m == CaptureMode::InPlace) {
                        modes[i] = CaptureMode::ByAddress;
                    }
                }
            }
            if !b.env_modes.is_empty() {
                if let Some(i) = b.env_modes.iter().position(|m| *m == CaptureMode::InPlace) {
                    b.env_modes[i] = CaptureMode::ByAddress;
                }
            }
        }
    });
    assert!(e1.iter().any(|m| m.contains("ByAddress") && (m.contains("non-bare") || m.contains("owned_refs"))), "{e1:?}");

    // 2. ByAddress changed to ByValue (even when callee env_modes is also rewritten to match, body still writes!).
    let e2 = verify_mutated(src, |bodies| {
        for b in bodies.iter_mut() {
            for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                if let StmtKind::Assign(_, Rvalue::Closure { modes, .. }) = &mut s.kind {
                    if let Some(i) = modes.iter().position(|m| *m == CaptureMode::ByAddress) {
                        modes[i] = CaptureMode::ByValue;
                    }
                }
            }
            if !b.env_modes.is_empty() {
                if let Some(i) = b.env_modes.iter().position(|m| *m == CaptureMode::ByAddress) {
                    b.env_modes[i] = CaptureMode::ByValue;
                }
            }
        }
    });
    assert!(e2.iter().any(|m| m.contains("ByValue") && m.contains("writes")), "{e2:?}");

    // 3. Removed required clone: owned capture replaced with Copy instead of Move(temp).
    let e3 = verify_mutated(src, |bodies| {
        for b in bodies.iter_mut() {
            for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                if let StmtKind::Assign(_, Rvalue::Closure { captures, owned_refs, .. }) = &mut s.kind {
                    if let Some(i) = owned_refs.iter().position(|o| *o) {
                        if let Operand::Move(p) = captures[i].clone() {
                            captures[i] = Operand::Copy(p);
                        }
                    }
                }
            }
        }
    });
    assert!(e3.iter().any(|m| m.contains("takes over the lease") && m.contains("only a Ref temporary")), "{e3:?}");

    // 5. Double move (double release) of the owned capture temporary.
    let e5 = verify_mutated(src, |bodies| {
        for b in bodies.iter_mut() {
            for bl in &mut b.blocks {
                if let Some(idx) = bl.stmts.iter().position(|s| matches!(&s.kind, StmtKind::Assign(_, Rvalue::Closure { owned_refs, .. }) if owned_refs.iter().any(|o| *o))) {
                    let dup = bl.stmts[idx].clone();
                    bl.stmts.insert(idx + 1, dup);
                    break;
                }
            }
        }
    });
    assert!(!e5.is_empty(), "expected verifier error on duplicated owned-ref closure construction");

    // 6. Missing required drop: InPlace managed ref with owned_refs=false.
    let e6 = verify_mutated(src, |bodies| {
        for b in bodies.iter_mut() {
            for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                if let StmtKind::Assign(_, Rvalue::Closure { owned_refs, .. }) = &mut s.kind {
                    owned_refs.fill(false);
                }
            }
        }
    });
    assert!(e6.iter().any(|m| m.contains("without owned_refs=true")), "{e6:?}");

    // 7. False owned_refs=true on non-managed capture (`sum: i32`).
    let e7 = verify_mutated(src, |bodies| {
        for b in bodies.iter_mut() {
            for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                if let StmtKind::Assign(_, Rvalue::Closure { owned_refs, modes, .. }) = &mut s.kind {
                    if let Some(i) = modes.iter().position(|m| *m == CaptureMode::ByAddress) {
                        owned_refs[i] = true;
                    }
                }
            }
        }
    });
    assert!(e7.iter().any(|m| m.contains("owned_refs=true")), "{e7:?}");

    // 7b. False owned_refs=true on container/enum (`Option<ArenaRef<Node>>` is not `is_managed_ref`).
    let opt_src = r#"
class Node { id: i32 }
fun takeOpt(o: Option<ArenaRef<Node>>): i32 {
    return when (o) {
        Some(r) => { r?.id ?: 0 }
        None => { 0 }
    }
}
fun once<F: FnOnce() -> i32>(f: F): i32 { return f() }
fun main(): i32 {
    val n = Node(2)
    val base: ArenaRef<Node> = n
    val o: Option<ArenaRef<Node>> = Option.Some(base)
    return once({ -> takeOpt(move o) })
}
"#;
    assert_eq!(verify_mutated(opt_src, |_| {}), Vec::<String>::new());
    let e7b = verify_mutated(opt_src, |bodies| {
        for b in bodies.iter_mut() {
            for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                if let StmtKind::Assign(_, Rvalue::Closure { owned_refs, .. }) = &mut s.kind {
                    owned_refs.fill(true);
                }
            }
        }
    });
    assert!(e7b.iter().any(|m| m.contains("managed=false")), "{e7b:?}");

    // 8. ByAddress on a Const operand.
    let e8 = verify_mutated(src, |bodies| {
        for b in bodies.iter_mut() {
            for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                if let StmtKind::Assign(_, Rvalue::Closure { captures, modes, .. }) = &mut s.kind {
                    if let Some(i) = modes.iter().position(|m| *m == CaptureMode::ByAddress) {
                        captures[i] = Operand::Const(bork::mir::Const::Int(0));
                    }
                }
            }
        }
    });
    assert!(e8.iter().any(|m| m.contains("ByAddress on a non-bare")), "{e8:?}");

    // 9. Mode mismatch between Rvalue::Closure and callee env_modes.
    let e9 = verify_mutated(src, |bodies| {
        for b in bodies.iter_mut() {
            if !b.env_modes.is_empty() {
                b.env_modes.reverse();
            }
        }
    });
    assert!(e9.iter().any(|m| m.contains("do not match callee env_modes")), "{e9:?}");

    // 10. P1 provenance: `owned_refs=true` + `Operand::Move(tmp)` where `tmp` came from `Rvalue::Use(Operand::Copy(var))`
    // instead of `RefOp::Clone` — already rejected by `check_takes` (`verify.rs:169, 698`), no redundant mechanism needed.
    let e10a = verify_mutated(src, |bodies| {
        for b in bodies.iter_mut() {
            for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                if let StmtKind::Ref(bork::mir::RefOp::Clone { dst, src }) = s.kind.clone() {
                    s.kind = StmtKind::Assign(dst, Rvalue::Use(src));
                }
            }
        }
    });
    assert!(e10a.iter().any(|m| m.contains("takes over the lease") && m.contains("only a Ref temporary")), "{e10a:?}");

    // 10b. P1 provenance: `owned_refs=true` + `Operand::Move(var)` (non-temp local) — also rejected by `check_takes`.
    let e10b = verify_mutated(src, |bodies| {
        for b in bodies.iter_mut() {
            let mut clone_src = None;
            for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                if let StmtKind::Ref(bork::mir::RefOp::Clone { dst, src }) = &s.kind {
                    clone_src = Some((dst.local, src.clone()));
                }
            }
            if let Some((tmp, orig)) = clone_src {
                if let Some(op_place) = orig.place().cloned() {
                    for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                        if let StmtKind::Assign(_, Rvalue::Closure { captures, owned_refs, .. }) = &mut s.kind {
                            for (c, o) in captures.iter_mut().zip(owned_refs.iter()) {
                                if *o && c.place().is_some_and(|p| p.local == tmp) {
                                    *c = Operand::Move(op_place.clone());
                                }
                            }
                        }
                    }
                }
            }
        }
    });
    assert!(e10b.iter().any(|m| m.contains("takes over the lease") && m.contains("only a Ref temporary")), "{e10b:?}");
}

#[test]
fn inv_2_8_llvm_ir_zeroes_moved_in_place_ref_slot_and_registers_drop() {
    let ir = emit_ir(mixed_ref_src());
    let closure_start = ir.match_indices("define ").map(|(i, _)| i).find(|i| ir[*i..].lines().next().is_some_and(|l| l.contains("main$closure0"))).expect("lifted closure body in IR");
    let closure_ir = &ir[closure_start..];
    let closure_end = closure_ir.find("\n}\n").expect("end of lifted closure");
    let closure_body = &closure_ir[..closure_end];
    // Case 4 (LLVM boundary): moving an InPlace Ref out of the closure env must call bork_ref_move_out (which zeroes the slot).
    assert!(closure_body.contains("@bork_ref_move_out"), "moved InPlace Ref must use bork_ref_move_out:\n{closure_body}");
}

/// D-M4-2 of #555, run: the `FnMut` behind a `Ref` keeps what it wrote, though the closure around the call is an `Fn` and is called twice. No name and no type parameter gets an `FnMut`
/// past an `Fn` bound, and an `FnOnce` does not come out of the `Ref` at all.
#[test]
fn an_fnmut_behind_a_reference_leaves_the_closure_an_fn() {
    let src = |items: &str, body: &str| {
        format!(
            "fun fn2<F: Fn() -> i32>(h: F): i32 {{ return h() + h() }}
fun mut2<F: FnMut() -> i32>(h: F): i32 {{
    val a = h()
    return a + h()
}}
class Q {{ on: FnMut(i32) -> i32 }}
class G<F> {{ on: F }}
{items}
fun main(): i32 {{
    var n = 10
    val f: FnMut(i32) -> i32 = move (n) {{ x ->
        n = n + x
        n
    }}
{body}
}}
"
        )
    };
    let opened = "if val x = k { x.on(1) } else { 0 }";
    // 11 + 12: one environment, written twice.
    for (name, items, body) in [
        ("ref", String::new(), format!("    val k: Ref<Q> = Q(f)\n    return fn2({{ -> {opened} }})")),
        ("arena_ref", String::new(), format!("    val k: ArenaRef<Q> = Q(f)\n    return fn2({{ -> {opened} }})")),
        ("parameter", format!("fun run(k: Ref<Q>): i32 {{ return fn2({{ -> {opened} }}) }}"), "    return run(Q(f))".into()),
        ("generic", format!("fun run<F: FnMut(i32) -> i32>(k: Ref<G<F>>): i32 {{ return fn2({{ -> {opened} }}) }}"), "    return run(G(f))".into()),
        ("direct_fnmut_bound", String::new(), "    return mut2({ -> f(1) })".into()),
        ("generic_fnmut_bound", "fun via<F: FnMut(i32) -> i32>(g: F): i32 { return mut2({ -> g(1) }) }".into(), "    return via(f)".into()),
    ] {
        common::run_all_modes(&format!("fnmut_{name}"), &src(&items, &body), 23);
    }
    for (name, items, body) in [
        ("direct", "", "    return fn2({ -> f(1) })"),
        ("object", "", "    val k = Q(f)\n    return fn2({ -> k.on(1) })"),
        ("object_alias", "", "    val k = Q(f)\n    val j = k\n    return fn2({ -> j.on(1) })"),
        ("generic", "fun via<F: FnMut(i32) -> i32>(g: F): i32 { return fn2({ -> g(1) }) }", "    return via(f)"),
        ("view_from_outside", "", "    val k: Ref<Q> = Q(f)\n    return if val x = k { fn2({ -> x.on(1) }) } else { 0 }"),
    ] {
        let said = build_fails(&format!("fnmut_bad_{name}"), &src(items, body));
        assert!(said.contains("the closure is `FnMut`"), "{name}: {said}");
    }
    // A second name for the closure: an `FnMut` has one owner, so it is moved, or refused where it sits in an object.
    let said = build_fails("fnmut_bad_alias", &src("", "    return fn2({ ->\n        val g = f\n        g(1)\n    })"));
    assert!(said.contains("the closure is `FnOnce`"), "alias: {said}");
    for (name, body) in [
        ("alias_inside", "    val k: Ref<Q> = Q(f)\n    return fn2({ -> if val x = k {\n        val g = x.on\n        g(1)\n    } else { 0 } })"),
        ("field_alias", "    val k = Q(f)\n    return fn2({ ->\n        val g = k.on\n        g(1)\n    })"),
        ("read_out_of_the_ref", "    val k: Ref<Q> = Q(f)\n    return if val x = k {\n        val g = x.on\n        fn2({ -> g(1) })\n    } else { 0 }"),
    ] {
        let said = build_fails(&format!("fnmut_bad_{name}"), &src("", body));
        assert!(said.contains("cannot take an `FnMut` out of field `on`"), "{name}: {said}");
    }
    for (name, body) in [
        ("inside", "    return fn2({ -> if val x = k { x.o() } else { 0 } })"),
        ("outside", "    return if val x = k { fn2({ -> x.o() }) } else { 0 }"),
    ] {
        let said = build_fails(&format!("fnonce_ref_{name}"), &src("class O { o: FnOnce() -> i32 }", &format!("    val k: Ref<O> = O({{ -> 6 }})\n{body}")));
        assert!(said.contains("cannot take an `FnOnce` out of field `o`"), "{name}: {said}");
    }
}

#[test]
fn debug_runtime_lease_audit_mixed_fnonce_clean() {
    let dir = scratch_dir("lease_audit_mixed");
    let input = dir.join("main.bork");
    let output = dir.join("main");
    let src = r#"
class Node { id: i32 }
fun eat(r: ArenaRef<Node>): i32 { return r?.id ?: 0 }
fun eatAdap(r: Ref<Node>): i32 { return r?.id ?: 0 }
fun once<F: FnOnce() -> i32>(f: F): i32 { return f() }
fun never<F: FnOnce() -> i32>(f: F): i32 { return 1 }
fun main(): i32 {
    val n = Node(6)
    var sum = 0
    val a: ArenaRef<Node> = n
    val g: Ref<Node> = n
    val r1 = once({ ->
        sum = sum + 2
        eat(move a) + eatAdap(move g)
    })
    val b: ArenaRef<Node> = n
    val r2 = never({ ->
        sum = sum + 10
        eat(move b)
    })
    return sum * 10 + r1 + r2
}
"#;
    fs::write(&input, src).unwrap();
    let build = Command::new(env!("CARGO_BIN_EXE_bork"))
        .args(["build", "-g", "-o"])
        .arg(&output)
        .arg(&input)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&build.stderr);
    assert_eq!(build.status.code(), Some(0), "debug-runtime build failed:\n{stderr}");
    // Verify across default, rc-hybrid, and tracing collector policies with strict lease audit.
    for policy in [None, Some("rc-hybrid"), Some("tracing")] {
        let mut cmd = Command::new(&output);
        cmd.env("BORK_LEASE_AUDIT", "1");
        if let Some(p) = policy {
            cmd.env("BORK_ADAPTIVE_GC", p);
        }
        let run = cmd.output().unwrap();
        let run_err = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.code(), Some(33), "policy={policy:?} stderr: {run_err}");
        let report = common::parse_audit_report(&run_err).unwrap_or_else(|e| panic!("policy={policy:?}: {e}\n{run_err}"));
        assert_eq!(report["outstanding"], 0, "policy={policy:?}: {report:?}");
    }
}

// --- #565: the arena of the environment, judged by the verifier without the planner ---

fn closure_writes(name: &str) -> String {
    fs::read_to_string(format!("{}/tests/fixtures/closure_writes/{name}.bork", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// Changes the arena of the `nth` closure literal with captures of the body that satisfies `body`, and returns what is refused.
fn with_env_arena(name: &str, body: &str, nth: usize, arena: impl Fn(&bork::mir::Body) -> bork::mir::ArenaTarget) -> Vec<String> {
    verify_mutated(&closure_writes(name), |bodies| {
        let b = bodies.iter_mut().find(|b| b.name == body).unwrap_or_else(|| panic!("no body {body}"));
        let to = arena(b);
        let literal = b
            .blocks
            .iter_mut()
            .flat_map(|k| &mut k.stmts)
            .filter_map(|s| match &mut s.kind {
                bork::mir::StmtKind::Assign(_, bork::mir::Rvalue::Closure { captures, arena, .. }) if !captures.is_empty() => Some(arena),
                _ => None,
            })
            .nth(nth)
            .expect("a closure literal with captures");
        assert_ne!(*literal, to, "the edit changes nothing");
        *literal = to;
    })
}

fn refused_for_the_home(errors: &[String]) {
    assert!(errors.iter().any(|e| e.contains("E2D ") || e.contains("Conf: a closure environment")), "{errors:?}");
}

#[test]
fn an_unchanged_environment_home_is_accepted() {
    for name in ["callable", "two_homes", "go_object_ref", "ok_callable", "cb_nested", "mixed_homes"] {
        assert_eq!(verify_mutated(&closure_writes(name), |_| {}), Vec::<String>::new(), "{name}");
    }
}

#[test]
fn an_environment_left_in_the_closures_own_region_is_refused() {
    use bork::mir::ArenaTarget;
    refused_for_the_home(&with_env_arena("two_homes", "main$closure4", 0, |_| ArenaTarget::Current));
    refused_for_the_home(&with_env_arena("go_object_ref", "main$closure2", 0, |_| ArenaTarget::Current));
}

#[test]
fn a_literal_assigned_straight_to_a_captured_variable_is_refused_outside_its_arena() {
    use bork::mir::{ArenaTarget, Rvalue, StmtKind};
    // The builder goes through a temporary; redirect the literal straight into `x` and drop the dead copy from `old`.
    let errors = verify_mutated(&closure_writes("two_homes"), |bodies| {
        let b = bodies.iter_mut().find(|b| b.name == "main$closure4").unwrap();
        let stmts = &mut b.blocks[0].stmts;
        let idx = stmts
            .iter()
            .position(|s| matches!(&s.kind, StmtKind::Assign(_, Rvalue::Closure { captures, .. }) if !captures.is_empty()))
            .expect("a closure literal with captures");
        let (old, x) = {
            let StmtKind::Assign(dst, Rvalue::Closure { arena, .. }) = &mut stmts[idx].kind else { unreachable!() };
            let ArenaTarget::Home(x) = *arena else { panic!("the literal is not homed: {arena:?}") };
            let old = dst.local;
            dst.local = x;
            *arena = ArenaTarget::Current;
            (old, x)
        };
        if let Some(copy_idx) = stmts.iter().position(|s| matches!(&s.kind, StmtKind::Assign(d, Rvalue::Use(Operand::Copy(s) | Operand::Move(s))) if d.local == x && s.local == old)) {
            stmts.remove(copy_idx);
        }
    });
    refused_for_the_home(&errors);
}

#[test]
fn the_home_of_another_captured_variable_is_refused() {
    // `two_homes` writes `a` and `b`: the environment put into the first must not be in the second's arena.
    let errors = with_env_arena("two_homes", "main$closure4", 0, |body| {
        let homes: Vec<_> = body
            .blocks
            .iter()
            .flat_map(|k| &k.stmts)
            .filter_map(|s| match &s.kind {
                bork::mir::StmtKind::Assign(_, bork::mir::Rvalue::Closure { arena, .. }) => Some(arena.clone()),
                _ => None,
            })
            .collect();
        homes[1].clone()
    });
    refused_for_the_home(&errors);
}

#[test]
fn the_home_of_a_variable_that_is_not_captured_is_refused() {
    let errors = with_env_arena("callable", "main", 0, |body| {
        let own = body.locals.iter().position(|d| d.name.as_deref() == Some("cb")).unwrap();
        bork::mir::ArenaTarget::Home(bork::mir::Local(own as u32))
    });
    assert!(errors.iter().any(|e| e.contains("env home:")), "{errors:?}");
}

use bork::mir::{ArenaTarget, BlockId, Body, Local, Operand, Place, Rvalue, Statement, StmtKind, TermKind, Terminator};

/// The first object write of the writing closure of `two_objects`, `a` being `_1` and `b` `_2`:
/// `_6 = closure in home(a); _7 = alloc in home(a); _7.0 = copy _6; a = copy _7`.
/// `edit` gets those four statements out of the body and puts back what it wants.
fn object_write(edit: impl FnOnce(&mut Body, [Statement; 4])) -> Vec<String> {
    verify_mutated(&closure_writes("two_objects"), |bodies| {
        let b = bodies.iter_mut().find(|b| b.name == "main$closure4").expect("the writing closure");
        let stmts = &mut b.blocks[0].stmts;
        let lit = stmts.iter().position(|s| matches!(s.kind, StmtKind::Assign(_, Rvalue::Closure { .. }))).unwrap();
        let alloc = stmts.iter().position(|s| matches!(s.kind, StmtKind::Alloc { .. })).unwrap();
        let field = stmts.iter().position(|s| matches!(&s.kind, StmtKind::Assign(d, _) if !d.is_bare())).unwrap();
        let store = field + 1 + stmts[field + 1..].iter().position(|s| matches!(&s.kind, StmtKind::Assign(d, _) if d.local == Local(1))).unwrap();
        let four = [stmts[lit].clone(), stmts[alloc].clone(), stmts[field].clone(), stmts[store].clone()];
        for i in [store, field, alloc, lit] {
            stmts.remove(i);
        }
        edit(b, four);
    })
}

/// Puts `new` where the four statements were: at the start of the writing closure's first block, after the region is entered.
fn put(b: &mut Body, new: impl IntoIterator<Item = Statement>) {
    let at = b.blocks[0].stmts.iter().position(|s| matches!(s.kind, StmtKind::RegionEnter(_))).map_or(0, |i| i + 1);
    b.blocks[0].stmts.splice(at..at, new);
}

fn with(like: &Statement, kind: StmtKind) -> Statement {
    Statement { kind, ..like.clone() }
}

/// A new local of the type of `like`.
fn another(b: &mut Body, like: Local) -> Local {
    let decl = b.locals[like.0 as usize].clone();
    b.locals.push(decl);
    Local(b.locals.len() as u32 - 1)
}

fn in_arena(mut literal: Statement, to: &ArenaTarget) -> Statement {
    let StmtKind::Assign(_, Rvalue::Closure { arena, .. }) = &mut literal.kind else { panic!("not a literal") };
    *arena = to.clone();
    literal
}

fn alloc_in(mut alloc: Statement, x: Local) -> Statement {
    let StmtKind::Alloc { arena, .. } = &mut alloc.kind else { panic!("not an allocation") };
    *arena = ArenaTarget::Home(x);
    alloc
}

/// The same literal without captures: `{ -> 1 }`.
fn captureless(mut literal: Statement) -> Statement {
    let StmtKind::Assign(_, Rvalue::Closure { function, captures, modes, owned_refs, .. }) = &mut literal.kind else { panic!("not a literal") };
    *function = "main$closure0".into();
    captures.clear();
    modes.clear();
    owned_refs.clear();
    literal
}

fn dst(s: &Statement) -> Place {
    match &s.kind {
        StmtKind::Assign(d, _) | StmtKind::Alloc { dst: d, .. } => d.clone(),
        other => panic!("{other:?}"),
    }
}

const A: Local = Local(1);
const B: Local = Local(2);

// D4: in `two_objects`, `a` and `b` share the same outer region, so `Home(B)` is valid by `outlives`
// and is tested separately in `d4_home_of_b_follows_outlives_for_var_and_field`.
fn wrong_arenas() -> [ArenaTarget; 2] {
    [ArenaTarget::Current, ArenaTarget::Region(bork::mir::RegionId(0))]
}

#[test]
fn a_literal_stored_straight_into_a_field_has_to_be_in_the_objects_home() {
    let direct = |arena: &ArenaTarget, keep_captures: bool| {
        object_write(|b, [lit, alloc, field, store]| {
            let mut lit = in_arena(lit, arena);
            if !keep_captures {
                lit = captureless(lit);
            }
            let StmtKind::Assign(to, _) = &mut lit.kind else { unreachable!() };
            *to = dst(&field);
            put(b, [alloc, lit, store]);
        })
    };
    assert_eq!(direct(&ArenaTarget::Home(A), true), Vec::<String>::new());
    for arena in wrong_arenas() {
        refused_for_the_home(&direct(&arena, true));
    }
    // A closure without captures is a constant.
    assert_eq!(direct(&ArenaTarget::Current, false), Vec::<String>::new());
}

#[test]
fn a_moved_or_copied_object_keeps_its_home() {
    // `_7` is handed on through `hops` before the field is written.
    let chain = |arena: &ArenaTarget, hops: &[fn(Place) -> Operand]| {
        object_write(|b, [lit, alloc, field, store]| {
            let mut new = vec![in_arena(lit, arena), alloc.clone()];
            let mut last = dst(&alloc).local;
            for hop in hops {
                let next = another(b, last);
                new.push(with(&alloc, StmtKind::Assign(Place::local(next), Rvalue::Use(hop(Place::local(last))))));
                last = next;
            }
            let (mut field, mut store) = (field, store);
            let StmtKind::Assign(to, _) = &mut field.kind else { unreachable!() };
            to.local = last;
            let StmtKind::Assign(_, Rvalue::Use(from)) = &mut store.kind else { unreachable!() };
            *from = Operand::Move(Place::local(last));
            new.extend([field, store]);
            put(b, new);
        })
    };
    for hops in [&[Operand::Copy as fn(Place) -> Operand][..], &[Operand::Move, Operand::Copy, Operand::Move]] {
        assert_eq!(chain(&ArenaTarget::Home(A), hops), Vec::<String>::new(), "{} hops", hops.len());
        for arena in wrong_arenas() {
            refused_for_the_home(&chain(&arena, hops));
        }
    }
}

/// `first` and `second` are the two arms of a branch, each allocating the object in the home it names.
fn two_homes_of_one_object(first: Local, second: Local, arena: &ArenaTarget, captures: bool) -> Vec<String> {
    object_write(|b, [lit, alloc, field, store]| {
        let mut lit = in_arena(lit, arena);
        if !captures {
            lit = captureless(lit);
        }
        let join = BlockId(b.blocks.len() as u32 + 2);
        let jump = |kind| Terminator { kind, ..b.blocks[0].term.clone().unwrap() };
        let template = b.blocks[0].clone();
        let arm = |x| {
            let mut block = template.clone();
            (block.stmts, block.term) = (vec![alloc_in(alloc.clone(), x)], Some(jump(TermKind::Goto(join))));
            block
        };
        let mut rest = b.blocks[0].clone();
        rest.stmts.retain(|s| !matches!(s.kind, StmtKind::RegionEnter(_) | StmtKind::StorageLive(_)));
        rest.stmts.splice(0..0, [field, store]);
        let (one, two) = (arm(first), arm(second));
        let branch = jump(TermKind::Switch { value: Operand::Const(bork::mir::Const::Int(0)), cases: vec![(0, BlockId(join.0 - 2))], otherwise: BlockId(join.0 - 1) });
        b.blocks[0].stmts.retain(|s| matches!(s.kind, StmtKind::RegionEnter(_) | StmtKind::StorageLive(_)));
        b.blocks[0].stmts.push(lit);
        b.blocks[0].term = Some(branch);
        b.blocks.extend([one, two, rest]);
    })
}

#[test]
fn an_object_with_two_possible_homes_takes_no_environment_with_captures() {
    assert_eq!(two_homes_of_one_object(A, A, &ArenaTarget::Home(A), true), Vec::<String>::new());
    for (first, second) in [(A, B), (B, A)] {
        refused_for_the_home(&two_homes_of_one_object(first, second, &ArenaTarget::Home(A), true));
        refused_for_the_home(&two_homes_of_one_object(first, second, &ArenaTarget::Home(B), true));
        assert_eq!(two_homes_of_one_object(first, second, &ArenaTarget::Current, false), Vec::<String>::new());
    }
}

#[test]
fn the_order_of_the_blocks_does_not_decide_the_home() {
    // Execution runs bb0, then the last block (allocation and first move), then the one before it (second move), then the one
    // before that (the writes): every use has a lower block number than its definition.
    let backwards = |arena: &ArenaTarget| {
        object_write(|b, [lit, alloc, field, store]| {
            let first = dst(&alloc).local;
            let (second, third) = (another(b, first), another(b, first));
            let n = b.blocks.len() as u32;
            let jump = |kind| Terminator { kind, ..b.blocks[0].term.clone().unwrap() };
            let hop = |to: Local, from: Local| with(&alloc, StmtKind::Assign(Place::local(to), Rvalue::Use(Operand::Move(Place::local(from)))));
            let mut writes = b.blocks[0].clone();
            writes.stmts.retain(|s| !matches!(s.kind, StmtKind::RegionEnter(_) | StmtKind::StorageLive(_)));
            let (mut field, mut store) = (field, store);
            let StmtKind::Assign(to, _) = &mut field.kind else { unreachable!() };
            to.local = third;
            let StmtKind::Assign(_, Rvalue::Use(from)) = &mut store.kind else { unreachable!() };
            *from = Operand::Move(Place::local(third));
            writes.stmts.splice(0..0, [field, store]);
            let (mut middle, mut start) = (b.blocks[0].clone(), b.blocks[0].clone());
            (middle.stmts, middle.term) = (vec![hop(third, second)], Some(jump(TermKind::Goto(BlockId(n)))));
            (start.stmts, start.term) = (vec![alloc.clone(), hop(second, first)], Some(jump(TermKind::Goto(BlockId(n + 1)))));
            let enter = jump(TermKind::Goto(BlockId(n + 2)));
            b.blocks[0].stmts.retain(|s| matches!(s.kind, StmtKind::RegionEnter(_) | StmtKind::StorageLive(_)));
            b.blocks[0].stmts.push(in_arena(lit, arena));
            b.blocks[0].term = Some(enter);
            b.blocks.extend([writes, middle, start]);
        })
    };
    assert_eq!(backwards(&ArenaTarget::Home(A)), Vec::<String>::new());
    for arena in wrong_arenas() {
        refused_for_the_home(&backwards(&arena));
    }
}

#[test]
fn an_environment_handed_on_through_temporaries_is_judged_where_it_arrives() {
    let handed = |arena: &ArenaTarget| {
        object_write(|b, [lit, alloc, field, store]| {
            let first = dst(&lit).local;
            let (second, third) = (another(b, first), another(b, first));
            let hop = |to: Local, from: Operand| with(&alloc, StmtKind::Assign(Place::local(to), Rvalue::Use(from)));
            let mut field = field;
            let StmtKind::Assign(_, Rvalue::Use(value)) = &mut field.kind else { unreachable!() };
            *value = Operand::Copy(Place::local(third));
            put(b, [in_arena(lit, arena), hop(second, Operand::Copy(Place::local(first))), hop(third, Operand::Move(Place::local(second))), alloc.clone(), field, store]);
        })
    };
    assert_eq!(handed(&ArenaTarget::Home(A)), Vec::<String>::new());
    for arena in wrong_arenas() {
        refused_for_the_home(&handed(&arena));
    }
}

#[test]
fn a_home_that_comes_round_a_loop_is_kept() {
    // bb0: the literal and an allocation in `home(a)`; a loop whose body allocates the object in `home(second)`; the writes
    // after it.
    let looped = |second: Local| {
        object_write(|b, [lit, alloc, field, store]| {
            let n = b.blocks.len() as u32;
            let jump = |kind| Terminator { kind, ..b.blocks[0].term.clone().unwrap() };
            let mut after = b.blocks[0].clone();
            after.stmts.retain(|s| !matches!(s.kind, StmtKind::RegionEnter(_) | StmtKind::StorageLive(_)));
            after.stmts.splice(0..0, [field, store]);
            let (mut head, mut round) = (b.blocks[0].clone(), b.blocks[0].clone());
            let test = TermKind::Switch { value: Operand::Const(bork::mir::Const::Int(0)), cases: vec![(0, BlockId(n + 1))], otherwise: BlockId(n + 2) };
            (head.stmts, head.term) = (Vec::new(), Some(jump(test)));
            (round.stmts, round.term) = (vec![alloc_in(alloc.clone(), second)], Some(jump(TermKind::Goto(BlockId(n)))));
            let enter = jump(TermKind::Goto(BlockId(n)));
            b.blocks[0].stmts.retain(|s| matches!(s.kind, StmtKind::RegionEnter(_) | StmtKind::StorageLive(_)));
            b.blocks[0].stmts.extend([in_arena(lit, &ArenaTarget::Home(A)), alloc]);
            b.blocks[0].term = Some(enter);
            b.blocks.extend([head, round, after]);
        })
    };
    assert_eq!(looped(A), Vec::<String>::new());
    refused_for_the_home(&looped(B));
}

/// Every `CopyInto` of the program, edited.
fn with_copies(name: &str, edit: impl Fn(&mut bork::mir::StmtKind)) -> Vec<String> {
    verify_mutated(&closure_writes(name), |bodies| {
        for s in bodies.iter_mut().flat_map(|b| &mut b.blocks).flat_map(|b| &mut b.stmts) {
            if matches!(s.kind, bork::mir::StmtKind::CopyInto { .. }) {
                edit(&mut s.kind);
            }
        }
    })
}

#[test]
fn an_environment_copied_into_the_wrong_arena_is_refused() {
    use bork::mir::{ArenaTarget, StmtKind};
    // `move_mv_outer_value`'s writer makes no literal: the copy alone says where the environment goes (#583).
    for name in ["move_mv_outer_value", "move_mv_both"] {
        assert_eq!(with_copies(name, |_| {}), Vec::<String>::new(), "{name}");
        refused_for_the_home(&with_copies(name, |k| {
            let StmtKind::CopyInto { arena, .. } = k else { unreachable!() };
            *arena = ArenaTarget::Current;
        }));
    }
}

#[test]
fn a_promote_does_not_prove_that_an_environment_moved() {
    use bork::mir::StmtKind;
    refused_for_the_home(&with_copies("move_mv_both", |k| {
        let StmtKind::CopyInto { dst, src, arena } = k.clone() else { unreachable!() };
        *k = StmtKind::Promote { dst, src, arena };
    }));
}

#[test]
fn a_borrowing_environment_is_not_moved_by_a_copy() {
    use bork::mir::{Operand, Rvalue, StmtKind};
    // Codegen gives no copy glue to an environment with `ByAddress`, so `CopyInto` hands the same one on. The source
    // program cannot store it; an edited plan that does is refused.
    let source = "fun main(): i32 {\n    var b: () -> i32 = { -> 2 }\n    var a: () -> i32 = { -> 1 }\n    val k = 5\n    val g = { ->\n        var n = 5\n        val t = { ->\n            n = n + 1\n            n\n        }\n        val r = t()\n        a = move (k) { -> k }\n        b = move a\n    }\n    g()\n    return b()\n}\n";
    assert_eq!(verify_mutated(source, |_| {}), Vec::<String>::new());
    let errors = verify_mutated(source, |bodies| {
        for body in bodies.iter_mut() {
            let literal = body.blocks.iter().flat_map(|b| &b.stmts).find_map(|s| match &s.kind {
                StmtKind::Assign(d, Rvalue::Closure { modes, .. }) if modes.contains(&bork::hir::CaptureMode::ByAddress) => Some(d.local),
                _ => None,
            });
            let Some(literal) = literal else { continue };
            let bound = body.blocks.iter().flat_map(|b| &b.stmts).find_map(|s| match &s.kind {
                StmtKind::Assign(d, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) if src.local == literal && d.is_bare() => Some(d.local),
                _ => None,
            });
            for b in &mut body.blocks {
                let Some(at) = b.stmts.iter().position(|s| matches!(s.kind, StmtKind::CopyInto { .. })) else { continue };
                if let StmtKind::Move { src, .. } = &mut b.stmts[at - 1].kind {
                    src.local = bound.unwrap_or(literal);
                }
            }
        }
    });
    refused_for_the_home(&errors);
}

#[test]
fn a_move_that_cannot_outlive_its_source_copies_nothing() {
    let source = "fun main(): i32 {\n    var cb: () -> i32 = { -> 1 }\n    val k = 5\n    val t: () -> i32 = move (k) { -> k }\n    if (true) {\n        val u: () -> i32 = move t\n        cb = { -> 3 }\n        val n = u()\n    }\n    return cb()\n}\n";
    assert_eq!(verify_mutated(source, |bodies| assert!(!bodies.iter().flat_map(|b| &b.blocks).flat_map(|b| &b.stmts).any(|s| matches!(s.kind, bork::mir::StmtKind::CopyInto { .. })))), Vec::<String>::new());
}

/// An object is no destination of a copy: `mir::escape` still sees the handle and refuses it (#583, #589).
#[test]
fn a_closure_moved_into_an_object_of_an_outer_block_stays_refused() {
    for store in ["h.cb = move t", "h = H(move t)"] {
        let src = format!("class H {{ cb: () -> i32 }}\nfun main(): i32 {{\n    var h = H({{ -> 1 }})\n    if (true) {{\n        val k = 5\n        val t: () -> i32 = move (k) {{ -> k }}\n        {store}\n    }}\n    return h.cb()\n}}\n");
        let messages: Vec<_> = bork::frontend::check(&src).diagnostics.into_iter().map(|d| d.message).collect();
        assert!(messages.iter().any(|m| m.contains("is freed before the value that stores it")), "{store}: {messages:?}");
    }
}

#[test]
fn the_objects_own_arena_is_that_of_the_object_named_when_the_literal_is_made() {
    // `_7` first names an object, then the one in `home(a)`: an environment made in the arena of the first is not the second's.
    let reused = |replaced_after_the_literal: bool| {
        object_write(|b, [lit, alloc, field, store]| {
            let object = dst(&alloc).local;
            let own = in_arena(lit, &ArenaTarget::ObjectArena(object));
            let mut first = alloc.clone();
            let StmtKind::Alloc { arena, .. } = &mut first.kind else { unreachable!() };
            *arena = ArenaTarget::Current;
            let new = if replaced_after_the_literal { [first, own, alloc, field, store] } else { [first, alloc, own, field, store] };
            put(b, new);
        })
    };
    assert_eq!(reused(false), Vec::<String>::new());
    refused_for_the_home(&reused(true));
}

#[test]
fn an_environment_moved_into_an_object_is_still_refused_by_the_front_end() {
    // The home of a captured variable must not read as "outlives everything" to the object-lifetime check.
    for name in ["moved_into_object", "moved_into_field"] {
        let src = fs::read_to_string(format!("{}/tests/fixtures/closure_writes_refused/{name}.bork", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let messages: Vec<_> = bork::frontend::check(&src).diagnostics.into_iter().map(|d| d.message).collect();
        assert!(messages.iter().any(|m| m.contains("is freed before the value that stores it")), "{name}: {messages:?}");
    }
}

#[test]
fn a_borrowed_object_keeps_its_home() {
    // `&rw h` is the object `h` itself: the field written through it is the field of the object in `home(a)`.
    let borrowed = |arena: &ArenaTarget| {
        object_write(|b, [lit, alloc, field, store]| {
            let object = dst(&alloc).local;
            let view = another(b, object);
            let borrow = with(&alloc, StmtKind::Borrow { dst: Place::local(view), src: Place::local(object), rw: true });
            let mut field = field;
            let StmtKind::Assign(to, _) = &mut field.kind else { unreachable!() };
            to.local = view;
            put(b, [in_arena(lit, arena), alloc.clone(), borrow, field, store]);
        })
    };
    assert_eq!(borrowed(&ArenaTarget::Home(A)), Vec::<String>::new());
    for arena in wrong_arenas() {
        refused_for_the_home(&borrowed(&arena));
    }
}

/// The bytes live at the peak of a loop that puts a new closure into an outer variable each time.
#[cfg(feature = "codegen")]
fn peak_of(name: &str, store: &str, rounds: u32) -> i64 {
    let src = format!("fun main(): i32 {{\n    var cb: () -> i32 = {{ -> 1 }}\n    var i = 0\n    while (i < {rounds}) {{\n        val k = 5\n        {store}\n        i = i + 1\n    }}\n    return cb()\n}}\n");
    let dir = scratch_dir(name);
    let (input, output) = (dir.join("main.bork"), dir.join("main"));
    std::fs::write(&input, src).unwrap();
    let built = std::process::Command::new(env!("CARGO_BIN_EXE_bork")).args(["build", "-o"]).arg(&output).arg(&input).status().unwrap();
    assert!(built.success(), "{name}");
    let run = std::process::Command::new(&output).env("BORK_ARENA_STATS", "1").output().unwrap();
    assert_eq!(run.status.code(), Some(5), "{name}");
    let stats = String::from_utf8_lossy(&run.stderr).into_owned();
    stats.split_whitespace().find_map(|w| w.strip_prefix("peak_live_bytes=")).unwrap_or_else(|| panic!("{stats}")).parse().unwrap()
}

/// A moved environment costs a copy, but leaves no more behind in the outer arena than the literal written there (#583).
#[cfg(feature = "codegen")]
#[test]
fn a_move_in_a_loop_retains_no_more_than_the_literal() {
    let moved = "val t: () -> i32 = move (k) { -> k }\n        cb = move t";
    let literal = "cb = move (k) { -> k }";
    let growth = |tag: &str, store: &str| peak_of(&format!("{tag}_many"), store, 2000) - peak_of(&format!("{tag}_few"), store, 1000);
    let (moved, literal) = (growth("retain_moved", moved), growth("retain_literal", literal));
    assert!(literal > 0, "the literal's environments stay in the outer arena: {literal}");
    assert_eq!(moved, literal);
}

fn verify_whole_program_mutated(source: &str, edit: impl FnOnce(&mut [bork::mir::Body])) -> Result<(), bork::mir::safepoint::Rejected> {
    let mut checked = bork::frontend::check(source);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
    let mut bodies = bork::mir::build::build_program(&mono, &checked.tcx).unwrap();
    edit(&mut bodies);
    bork::mir::safepoint::verify_program(bodies, &checked.tcx).map(|_| ())
}

/// D4: `Home(B)` is judged by `outlives(home(b), home(a))` — accepted when `b` lives at least as long as `a`,
/// refused when `b` lives in a shorter inner block, for both a variable and an object field.
#[test]
fn d4_home_of_b_follows_outlives_for_var_and_field() {
    let var_src = |inner: bool| {
        let (open, close) = if inner { ("if (true) {", "}") } else { ("", "") };
        format!(
            "fun main(): i32 {{\n\
    var a: () -> i32 = {{ -> 1 }}\n\
    val k = 5\n\
    val m = 5\n\
    {open}\n\
        var b: () -> i32 = {{ -> 2 }}\n\
        val g = {{\n ->\n\
            a = move (k) {{ -> k }}\n\
            b = move (m) {{ -> m }}\n\
        }}\n\
        g()\n\
        val r = b()\n\
    {close}\n\
    return a()\n\
}}\n"
        )
    };
    let obj_src = |inner: bool| {
        let (open, close) = if inner { ("if (true) {", "}") } else { ("", "") };
        format!(
            "class H {{ cb: () -> i32 }}\n\
fun main(): i32 {{\n\
    var a = H({{ -> 1 }})\n\
    val k = 5\n\
    val m = 5\n\
    {open}\n\
        var b = H({{ -> 2 }})\n\
        val g = {{\n ->\n\
            a = H(move (k) {{ -> k }})\n\
            b = H(move (m) {{ -> m }})\n\
        }}\n\
        g()\n\
        val r = b.cb()\n\
    {close}\n\
    return a.cb()\n\
}}\n"
        )
    };
    let redirect_first_home_to_b = |bodies: &mut [Body]| {
        let w = bodies.iter_mut().find(|b| b.name.starts_with("main$closure") && b.env_modes.contains(&bork::hir::CaptureMode::ByAddress)).expect("writer");
        let homes: Vec<Local> = w
            .blocks
            .iter()
            .flat_map(|k| &k.stmts)
            .filter_map(|s| match &s.kind {
                StmtKind::Assign(_, Rvalue::Closure { captures, arena: ArenaTarget::Home(x), .. }) if !captures.is_empty() => Some(*x),
                StmtKind::Alloc { arena: ArenaTarget::Home(x), .. } => Some(*x),
                _ => None,
            })
            .collect();
        let first = homes[0];
        let second = homes.into_iter().find(|&x| x != first).expect("second home");
        let mut changed = false;
        for s in w.blocks.iter_mut().flat_map(|k| &mut k.stmts) {
            if let StmtKind::Assign(_, Rvalue::Closure { captures, arena, .. }) = &mut s.kind {
                if !captures.is_empty() && *arena == ArenaTarget::Home(first) {
                    *arena = ArenaTarget::Home(second);
                    changed = true;
                    break;
                }
            }
        }
        assert!(changed, "must redirect first closure literal to Home(B)");
    };
    // Positive: `b` in same outer region -> `Home(B)` accepted for both var and obj.
    assert!(verify_whole_program_mutated(&var_src(false).replace("{\n ->", "{ ->"), redirect_first_home_to_b).is_ok(), "D4 var outer");
    assert!(verify_whole_program_mutated(&obj_src(false).replace("{\n ->", "{ ->"), redirect_first_home_to_b).is_ok(), "D4 obj outer");
    // Negative: `b` in inner block -> `Home(B)` refused with EnvLifetime for both var and obj.
    let err_var = verify_whole_program_mutated(&var_src(true).replace("{\n ->", "{ ->"), redirect_first_home_to_b).err().expect("D4 var inner must refuse");
    assert!(err_var.is_env_lifetime_only(), "D4 var inner: {err_var:?}");
    let err_obj = verify_whole_program_mutated(&obj_src(true).replace("{\n ->", "{ ->"), redirect_first_home_to_b).err().expect("D4 obj inner must refuse");
    assert!(err_obj.is_env_lifetime_only(), "D4 obj inner: {err_obj:?}");
}

/// R9: replacing an object captured by address after closure creation invalidates `ObjectArena(h)` on edited MIR.
#[test]
fn r9_addressed_capture_replacement_refused_on_edited_mir() {
    let src = "class H { cb: () -> i32 }\n\
fun main(): i32 {\n\
    var h = H({ -> 1 })\n\
    val other = H({ -> 2 })\n\
    val k = 5\n\
    val g = { ->\n\
        h.cb = move (k) { -> k }\n\
    }\n\
    g()\n\
    return h.cb() + other.cb()\n\
}\n";
    assert!(verify_whole_program_mutated(src, |_| {}).is_ok());
    let mut checked = bork::frontend::check(src);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
    let mut bodies = bork::mir::build::build_program(&mono, &checked.tcx).unwrap();
    let w = bodies.iter_mut().find(|b| b.name.starts_with("main$closure") && b.env_modes.contains(&bork::hir::CaptureMode::ByAddress)).expect("writer");
    let h = w.locals.iter().enumerate().find_map(|(i, d)| (d.name.as_deref() == Some("h")).then_some(Local(i as u32))).expect("h");
    let tpl = w.blocks[0].stmts.iter().find(|s| matches!(s.kind, StmtKind::Assign(_, Rvalue::Closure { .. }))).unwrap().clone();
    // R9: save `old_h = copy h` (caller's arena), replace `h` with a fresh `H` in `Current`,
    // allocate closure in `ObjectArena(h)` (now `Current`), and store it into `old_h.cb` (caller's arena).
    let old_h = another(w, h);
    w.locals[old_h.0 as usize].kind = bork::mir::LocalKind::Temp;
    let new_h = another(w, h);
    w.locals[new_h.0 as usize].kind = bork::mir::LocalKind::Temp;
    let save_old = with(&tpl, StmtKind::Assign(Place::local(old_h), Rvalue::Use(Operand::Copy(Place::local(h)))));
    let alloc = with(&tpl, StmtKind::Alloc { dst: Place::local(new_h), kind: bork::mir::AllocKind::Object { class: "H".into() }, arena: ArenaTarget::Current });
    let rebind = with(&tpl, StmtKind::Assign(Place::local(h), Rvalue::Use(Operand::Copy(Place::local(new_h)))));
    for s in w.blocks[0].stmts.iter_mut() {
        match &mut s.kind {
            StmtKind::Assign(_, Rvalue::Closure { arena, .. }) => *arena = ArenaTarget::ObjectArena(h),
            StmtKind::Assign(dst, _) if !dst.is_bare() && dst.local == h => dst.local = old_h,
            _ => {}
        }
    }
    let pos = w.blocks[0].stmts.iter().position(|s| matches!(s.kind, StmtKind::Assign(_, Rvalue::Closure { .. }))).unwrap();
    w.blocks[0].stmts.splice(pos..pos, [save_old, alloc, rebind]);
    let w_name = w.name.clone();
    let sums = bork::mir::Summaries::of(&bodies, &checked.tcx);
    let w_ref = bodies.iter().find(|b| b.name == w_name).unwrap();
    let w_errs = bork::mir::verify::verify_with(w_ref, &checked.tcx, &sums);
    assert!(
        w_errs.iter().any(|e| e.kind == bork::mir::verify::VerifyKind::EnvLifetime),
        "R9 writer must refuse ObjectArena(h) replacement with EnvLifetime: {w_errs:?}"
    );
    // Whole-program verification must also refuse (SP takes priority over EnvLifetime in `main`, per #628).
    assert!(bork::mir::safepoint::verify_program(bodies, &checked.tcx).is_err(), "R9 whole program must be refused");
}

/// Edited MIR: `CopyInto` into an inner region (even with empty `moves`), literal in `Root` accepted,
/// unread field store refused.
#[test]
fn edited_mir_env_lifetime_judgments() {
    let late = "class H { cb: () -> i32 }\nfun mk(k: i32): H { return H(move (k) { -> k }) }\nfun main(): i32 {\n\
    var c: () -> i32 = { -> 1 }\n\
    val u = mk(5)\n\
    if (true) {\n\
        val t: () -> i32 = u.cb\n\
        c = move t\n\
    }\n\
    return c()\n}\n";
    let err = verify_whole_program_mutated(late, |bodies| {
        for s in bodies.iter_mut().filter(|b| b.name == "main").flat_map(|b| &mut b.blocks).flat_map(|b| &mut b.stmts) {
            if let StmtKind::CopyInto { arena, .. } = &mut s.kind {
                *arena = ArenaTarget::Region(bork::mir::RegionId(1));
            }
        }
    })
    .err()
    .expect("CopyInto into inner region must be refused");
    assert!(err.is_env_lifetime_only(), "late CopyInto: {err:?}");

    let root_src = "class H { cb: () -> i32 }\nfun main(): i32 {\n\
    var h = H({ -> 1 })\n\
    val k = 5\n\
    if (true) {\n\
        val f = move (k) { -> k }\n\
        val z = f()\n\
    }\n\
    return h.cb()\n}\n";
    assert!(verify_whole_program_mutated(root_src, |bodies| {
        for s in bodies.iter_mut().filter(|b| b.name == "main").flat_map(|b| &mut b.blocks).flat_map(|b| &mut b.stmts) {
            if let StmtKind::Assign(_, Rvalue::Closure { captures, arena, .. }) = &mut s.kind {
                if !captures.is_empty() {
                    *arena = ArenaTarget::Root;
                }
            }
        }
    })
    .is_ok(), "literal in Root must be accepted");
}

/// #573 PR 4: `ef_wr_t` (deferred past neutral MIR `escape::check` alongside `ef_in_t`) is refused by
/// executable-MIR `Envs` (`VerifyKind::EnvLifetime`) because `mir::plan` leaves `E.A` in `object_arena(_1)`.
#[test]
fn ef_wr_t_is_refused_by_executable_env_lifetime() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/closure_writes_refused/ef_wr_t.bork");
    let src = fs::read_to_string(&path).unwrap();
    let err = verify_whole_program_mutated(&src, |_| {}).err().expect("ef_wr_t must be refused by verify_program");
    assert!(err.is_env_lifetime_only(), "ef_wr_t must be EnvLifetime-only: {err:?}");
    assert!(err.errors.iter().any(|e| e.note.as_deref().is_some_and(|n| n.contains("`h`"))), "expected note naming `h`: {err:?}");
}

/// #573 PR 4 (mutation 36): an invalid store into a captured variable is refused at the store itself,
/// even when the variable is overwritten with a safe closure before `Return`.
#[test]
fn an_overwritten_store_into_a_captured_variable_is_still_refused_at_the_store() {
    let src = "fun main(): i32 {\n\
    var a: () -> i32 = { -> 1 }\n\
    val k = 5\n\
    val g = { ->\n\
        a = { -> 2 }\n\
        0\n\
    }\n\
    if (true) {\n\
        a = move (k) { -> k }\n\
        a = { -> 9 }\n\
    }\n\
    g()\n\
    return a()\n}\n";
    let err = verify_whole_program_mutated(src, |bodies| {
        let m = bodies.iter_mut().find(|b| b.name == "main").expect("main");
        for s in m.blocks.iter_mut().flat_map(|b| &mut b.stmts) {
            if let StmtKind::Assign(_, Rvalue::Closure { captures, arena, .. }) = &mut s.kind {
                if !captures.is_empty() {
                    *arena = ArenaTarget::Current;
                }
            }
        }
    })
    .err()
    .expect("overwritten invalid store must still be refused");
    assert!(err.is_env_lifetime_only(), "{err:?}");
    assert!(err.errors.iter().any(|e| e.message.contains("write of an exposed variable")), "{err:?}");
}

/// #573 PR 4 (mutation 46): overwriting a local holding a short-lived environment with a captureless closure
/// replaces the old environment fact so storing the new closure into an outer variable passes.
#[test]
fn overwriting_a_local_env_with_a_captureless_closure_clears_the_old_env() {
    let src = "fun main(): i32 {\n\
    var cb: () -> i32 = { -> 1 }\n\
    val k = 5\n\
    if (true) {\n\
        var t: () -> i32 = move (k) { -> k }\n\
        t = { -> 9 }\n\
        cb = move t\n\
    }\n\
    return cb()\n}\n";
    assert!(verify_whole_program_mutated(src, |bodies| {
        let m = bodies.iter_mut().find(|b| b.name == "main").unwrap();
        for s in m.blocks.iter_mut().flat_map(|b| &mut b.stmts) {
            match &mut s.kind {
                StmtKind::Assign(_, Rvalue::Closure { captures, arena, .. }) if !captures.is_empty() => *arena = ArenaTarget::Current,
                StmtKind::CopyInto { arena, .. } => *arena = ArenaTarget::Current,
                _ => {}
            }
        }
    })
    .is_ok(), "captureless overwrite must clear prior local env");
}
