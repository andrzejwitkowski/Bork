#![cfg(feature = "codegen")]

use std::fs;
use std::path::{Path, PathBuf};
use std::os::unix::process::ExitStatusExt;
use std::process::Command;

/// `abort()` raises SIGABRT; a crash from a wild read would show another signal.
fn libc_sigabrt() -> i32 {
    6
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn bork_build(dir: &Path, source: &str) -> (std::process::Output, PathBuf) {
    let input = dir.join("main.bork");
    let output = dir.join("main");
    fs::write(&input, source).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_bork"))
        .arg("build")
        .arg("-o")
        .arg(&output)
        .arg(&input)
        .output()
        .unwrap();
    (result, output)
}

#[test]
fn builds_return_constant() {
    let dir = scratch_dir("builds_return_constant");
    let (build, binary) = bork_build(&dir, "fun main(): i32 {\n    return 7\n}\n");
    assert_eq!(
        build.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    let run = Command::new(&binary).output().unwrap();
    assert_eq!(run.status.code(), Some(7));
}

#[test]
fn builds_reject_program_without_main() {
    let dir = scratch_dir("builds_reject_program_without_main");
    let (build, binary) = bork_build(&dir, "fun helper(): i32 { return 7 }\n");
    let stderr = String::from_utf8_lossy(&build.stderr);

    assert_eq!(build.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.contains("codegen"), "stderr: {stderr}");
    assert!(stderr.contains("main"), "stderr: {stderr}");
    assert!(!binary.exists());
}

#[test]
fn gate_rejection_exits_one_without_binary() {
    let dir = scratch_dir("gate_rejection_exits_one_without_binary");
    let (build, binary) = bork_build(
        &dir,
        "fun main(): i64 {\n\
             return 0\n\
         }\n",
    );
    assert_eq!(build.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&build.stderr).contains("`main` must take no parameters"), "{}", String::from_utf8_lossy(&build.stderr));
    assert!(!binary.exists());
}

#[test]
fn moving_a_class_passes_its_handle() {
    let dir = scratch_dir("move_class");
    let (build, binary) = bork_build(
        &dir,
        "class Node { value: i32 }\nfun main(): i32 {\n var source = Node(42)\n val moved = move source\n return moved.value\n}",
    );
    assert_eq!(build.status.code(), Some(0), "{}", String::from_utf8_lossy(&build.stderr));
    assert_eq!(std::process::Command::new(&binary).status().unwrap().code(), Some(42));
}

fn build_and_run(name: &str, source: &str) -> std::process::Output {
    let dir = scratch_dir(name);
    let (build, binary) = bork_build(&dir, source);
    assert_eq!(
        build.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    Command::new(&binary).output().unwrap()
}

#[test]
fn builds_calls_locals_and_if() {
    let run = build_and_run(
        "builds_calls_locals_and_if",
        "fun add(a: i32, b: i32): i32 { return a + b }\n\
         fun main(): i32 {\n\
             val x = add(40, 2)\n\
             if (x > 40) { return x } else { return 0 }\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(42));
}

#[test]
fn builds_assignment_nested_blocks_and_i64() {
    let run = build_and_run(
        "builds_assignment_nested_blocks_and_i64",
        "fun sub(a: i64, b: i64): i64 { return a - b }\n\
         fun main(): i32 {\n\
             var total = 1\n\
             {\n\
                 val big: i64 = 100\n\
                 total = total + 6\n\
                 if (sub(big, 50) > 40) { return total * 6 }\n\
             }\n\
             return 1\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(42));
}

#[test]
fn builds_value_if_and_unit_functions() {
    let run = build_and_run(
        "builds_value_if_and_unit_functions",
        "fun noop(n: i32) { val m = n / 2 }\n\
         fun pick(flag: i32): i32 {\n\
             val v = if (flag == 1) { 40 } else { 7 }\n\
             return v + 2\n\
         }\n\
         fun main(): i32 {\n\
             noop(4)\n\
             return pick(1)\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(42));
}

#[test]
fn builds_unit_main_exits_zero() {
    let run = build_and_run(
        "builds_unit_main_exits_zero",
        "fun main() {\n    val x = 3\n}\n",
    );
    assert_eq!(run.status.code(), Some(0));
}

#[test]
fn builds_nullable_ref_navigation_and_return() {
    let run = build_and_run(
        "builds_nullable_ref_navigation_and_return",
        "class Holder {\n text: String?\n count: i32?\n }\n\
         fun missing(): String? { return None }\n\
         fun main(): i32 {\n\
             val reference: ArenaRef<Holder> = Holder(None, None)\n\
             if (missing() == None && reference?.text == None && reference?.count == None) { return 7 }\n\
             return 0\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(7));
}

#[test]
fn builds_nullable_array_navigation_length() {
    let run = build_and_run(
        "builds_nullable_array_navigation_length",
        r#"
class Holder { values: [i32; 2] }
fun main(): i32 {
    val present: ArenaRef<Holder> = Holder([11, 22])
    val missing: ArenaRef<Holder> = None
    if (missing?.values?.length == None) { return present?.values?.length ?: 0 }
    return 0
}
"#,
    );
    assert_eq!(run.status.code(), Some(2));
}

#[test]
fn builds_ref_equality() {
    let run = build_and_run(
        "builds_ref_equality",
        "class Box { value: i32 }\n\
         fun main(): i32 {\n\
             val first: ArenaRef<Box> = Box(1)\n\
             val same = first\n\
             val other: ArenaRef<Box> = Box(1)\n\
             if (first == same && first != other && first != None) { return 7 }\n\
             return 0\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(7));
}

#[test]
fn builds_presence_result_buffers() {
    let run = build_and_run(
        "builds_presence_result_buffers",
        r#"
class Holder { values: [i32; 2] }
fun make(): ArenaRef<Holder> { return Holder([11, 22]) }
fun main() {
    val reference = make()
    val fallback = [0, 0]
    val values = when reference {
        Some(holder) => {
            val other = make()
            when other {
                Some(inner) => { inner.values }
                None => { fallback }
            }
        }
        None => { fallback }
    }
    {
        val overwrite = [99, 99]
        println(overwrite[0])
    }
    println(values[1])
}
"#,
    );
    assert_eq!(run.status.code(), Some(0), "{}", String::from_utf8_lossy(&run.stderr));
    assert_eq!(stdout_of(&run), "99\n22\n");
}

#[test]
fn builds_ref_returned_from_if() {
    let run = build_and_run(
        "builds_ref_returned_from_if",
        "class Box { value: i32 }\n\
         fun make(flag: bool): ArenaRef<Box> {\n\
             return if (flag) { Box(7) } else { Box(9) }\n\
         }\n\
         fun main(): i32 {\n\
             val local: ArenaRef<Box> = if (true) { Box(5) } else { Box(6) }\n\
             val reference = make(true)\n\
             if val first = local {\n\
                 if val live = reference { return first.value + live.value }\n\
             }\n\
             return 0\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(12), "{}", String::from_utf8_lossy(&run.stderr));
}

#[test]
fn builds_ref_returned_after_conditional_assignment() {
    let run = build_and_run(
        "builds_ref_returned_after_conditional_assignment",
        r#"
class Box { value: i32 }
fun make(flag: bool): ArenaRef<Box> {
    var reference: ArenaRef<Box> = Box(7)
    if (flag) { reference = Box(9) }
    return reference
}
fun main(): i32 {
    val reference = make(false)
    if val live = reference { return live.value }
    return 0
}
"#,
    );
    assert_eq!(run.status.code(), Some(7), "{}", String::from_utf8_lossy(&run.stderr));
}

#[test]
fn builds_arena_ref_copies_to_var_and_child_scope() {
    let run = build_and_run(
        "builds_arena_ref_copies_to_var_and_child_scope",
        r#"
class Box { value: i32 }
fun main(): i32 {
    val reference: ArenaRef<Box> = Box(7)
    var copy: ArenaRef<Box> = reference
    if (true) {
        val child = copy
        if val live = child { return live.value }
    }
    return 0
}
"#,
    );
    assert_eq!(run.status.code(), Some(7));
}

#[test]
fn builds_record_length_field() {
    let run = build_and_run(
        "builds_record_length_field",
        "class Count { length: i32 }\nfun main(): i32 { return Count(7).length }\n",
    );
    assert_eq!(run.status.code(), Some(7));
}

#[test]
fn builds_ref_assigned_out_of_loop() {
    let run = build_and_run(
        "builds_ref_assigned_out_of_loop",
        "class Box { value: i32 }\n\
         class Holder { target: ArenaRef<Box> }\n\
         fun make(value: i32): ArenaRef<Box> { return Box(value) }\n\
         fun main(): i32 {\n\
             var saved: ArenaRef<Holder> = None\n\
             for (i in 0..3) {\n\
                 val reference = make(i)\n\
                 saved = Holder(reference)\n\
             }\n\
             if val holder = saved {\n\
                 if val live = holder.target { return 1 }\n\
             }\n\
             return 0\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(0), "{}", String::from_utf8_lossy(&run.stderr));
}

#[test]
fn builds_confined_ref_cleanup() {
    let run = build_and_run(
        "builds_confined_ref_cleanup",
        "class Box { value: i32 }\n\
         fun main(): i32 {\n\
             val item = Box(7)\n\
             val reference: ArenaRef<Box> = item\n\
             if val live = reference { return live.value }\n\
             return 0\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(7));
}

#[test]
fn builds_scoped_ref_cleanup_across_loop_reset() {
    let run = build_and_run(
        "builds_scoped_ref_cleanup_across_loop_reset",
        "class Box { value: i32 }\n\
         fun main(): i32 {\n\
             var total = 0\n\
             for (i in 0..2) {\n\
                 val item = Box(7)\n\
                 val reference: ArenaRef<Box> = item\n\
                 if val live = reference { total = total + live.value }\n\
             }\n\
             return total\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(14));
}

#[test]
fn builds_returned_ref_to_record_argument() {
    let run = build_and_run(
        "builds_returned_ref_to_record_argument",
        "class Node { value: i32 }\n\
         fun keep(node: Node): ArenaRef<Node> { return node }\n\
         fun main(): i32 {\n\
             val node = Node(7)\n\
             val reference = keep(node)\n\
             if val live = reference { return live.value }\n\
             return 0\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(7));
}

#[test]
fn builds_record_owned_field_payloads() {
    let run = build_and_run(
        "builds_record_owned_field_payloads",
        "class Holder { text: String\n\
         values: [i32; 2] }\n\
         fun make(): ArenaRef<Holder> {\n\
             val text = concat(\"a\", \"b\")\n\
             val values = [11, 22]\n\
             val holder = Holder(text, values)\n\
             return holder\n\
         }\n\
         fun main() {\n\
             val reference = make()\n\
             if val holder = reference {\n\
                 println(holder.text)\n\
                 println(holder.values[1])\n\
             }\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(stdout_of(&run), "ab\n22\n");
}

#[test]
fn builds_record_owned_field_assignment_payloads() {
    let run = build_and_run(
        "builds_record_owned_field_assignment_payloads",
        "class Holder { text: String\n\
         values: [i32; 2] }\n\
         fun main() {\n\
             val holder = Holder(\"init\", [0, 0])\n\
             {\n\
                 holder.text = concat(\"x\", \"y\")\n\
                 holder.values = [11, 22]\n\
             }\n\
             println(holder.text)\n\
             println(holder.values[1])\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(stdout_of(&run), "xy\n22\n");
}

#[test]
fn builds_record_ref_array_owned_payload() {
    let run = build_and_run(
        "builds_record_ref_array_owned_payload",
        "class Node { value: i32 }\n\
         class Holder { refs: [ArenaRef<Node>; 2] }\n\
         fun make(): ArenaRef<Holder> {\n\
             val node = Node(7)\n\
             val reference: ArenaRef<Node> = node\n\
             val refs = [reference, None]\n\
             val holder = Holder(refs)\n\
             return holder\n\
         }\n\
         fun main(): i32 {\n\
             val reference = make()\n\
             if val holder = reference {\n\
                 val candidate = holder.refs[0]\n\
                 if val node = candidate { return node.value }\n\
             }\n\
             return 0\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(7));
}

#[test]
fn build_rejects_invalid_arena_ref_targets() {
    for (name, source) in [
        ("rejects_ref_string", "fun main() { val x: ArenaRef<String> = None }\n"),
        (
            "rejects_ref_array",
            "fun main() { val x: ArenaRef<[i32; 2]> = None }\n",
        ),
        (
            "rejects_ref_nullable_class",
            "class Box { value: i32 }\nfun main() { val x: ArenaRef<Box?> = None }\n",
        ),
    ] {
        let dir = scratch_dir(name);
        let (build, binary) = bork_build(&dir, source);
        let stderr = String::from_utf8_lossy(&build.stderr);
        assert_eq!(build.status.code(), Some(1), "stderr: {stderr}");
        assert!(
            stderr.contains("ArenaRef target must be a non-nullable class"),
            "stderr: {stderr}"
        );
        assert!(!binary.exists());
    }
}

#[test]
fn build_rejects_invalid_safe_class_field() {
    for (name, source) in [
        (
            "rejects_safe_owned_class",
            "class Box { value: i32 }\nfun main() {\n val box = Box(1)\n box?.value\n}\n",
        ),
        (
            "rejects_safe_nullable_class",
            "class Box { value: i32 }\nfun main() {\n val box: Box? = None\n box?.value\n}\n",
        ),
    ] {
        let dir = scratch_dir(name);
        let (build, binary) = bork_build(&dir, source);
        let stderr = String::from_utf8_lossy(&build.stderr);
        assert_eq!(build.status.code(), Some(1), "stderr: {stderr}");
        assert!(stderr.contains("?. on a class field requires ArenaRef<T> or Ref<T>"), "stderr: {stderr}");
        assert!(!binary.exists());
    }
}

#[test]
fn builds_safe_ref_navigation_cleanup() {
    let run = build_and_run(
        "builds_safe_ref_navigation_cleanup",
        "class Box { value: i32 }\n\
         fun main(): i32 {\n\
             val item = Box(7)\n\
             val reference: ArenaRef<Box> = item\n\
             val value = reference?.value\n\
             return value ?: 0\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(7));
}

#[test]
fn builds_for_loop_sum() {
    let run = build_and_run(
        "builds_for_loop_sum",
        "fun main(): i32 {\n\
             var total = 0\n\
             for (i in 0..5) {\n\
                 total = total + i\n\
             }\n\
             return total\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(10));
}

#[test]
fn builds_nested_loops_with_regions_and_early_return() {
    let run = build_and_run(
        "builds_nested_loops_with_regions_and_early_return",
        "fun main(): i32 {\n\
             var total = 0\n\
             for (i in 0..4) {\n\
                 for (j in i..4) {\n\
                     if (j > i) { total = total + 1 } else { { total = total + 0 } }\n\
                 }\n\
             }\n\
             for (k in 0..100) {\n\
                 if (k == 3) { return total * 10 + k }\n\
             }\n\
             return 0\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(63));
}

fn stdout_of(run: &std::process::Output) -> &str {
    std::str::from_utf8(&run.stdout).unwrap()
}

#[test]
fn builds_println_literal() {
    let run = build_and_run(
        "builds_println_literal",
        "fun main() {\n    println(\"hi\")\n}\n",
    );
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(stdout_of(&run), "hi\n");
}

#[test]
fn builds_shared_read_from_nested_block() {
    let run = build_and_run(
        "builds_shared_read_from_nested_block",
        "fun main() {\n\
             val s = \"x\"\n\
             {\n\
                 println(s)\n\
             }\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(stdout_of(&run), "x\n");
}

#[test]
fn builds_move_then_print_strings_and_ints() {
    let run = build_and_run(
        "builds_move_then_print_strings_and_ints",
        "fun main() {\n\
             var s = \"ab\"\n\
             val t = move s\n\
             println(t)\n\
             print(4)\n\
             println(2)\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(stdout_of(&run), "ab\n42\n");
}

#[test]
fn builds_trailing_print_without_newline_is_flushed() {
    let run = build_and_run(
        "builds_trailing_print_without_newline_is_flushed",
        "fun main() {\n\
             println(1)\n\
             print(\"tail\")\n\
             print(7)\n\
         }\n",
    );
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(stdout_of(&run), "1\ntail7");
}

#[test]
fn build_accepts_mvp_sample_with_a_trailing_closure() {
    let dir = scratch_dir("build_accepts_mvp_sample_with_a_trailing_closure");
    let (build, binary) = bork_build(&dir, bork::MVP_SAMPLE);
    let stderr = String::from_utf8_lossy(&build.stderr);
    assert_eq!(build.status.code(), Some(0), "stderr: {stderr}");
    assert!(binary.exists());
}

/// Requires `cargo test --features codegen` and LLVM 23 (see CI `bundle-llvm` smoke).
#[test]
fn builds_reference_param_in_while() {
    let run = build_and_run(
        "builds_reference_param_in_while",
        "fun bump(buf: &rw [i32; 2]) {\n\
            buf[0] = 9\n\
        }\n\
        fun main(): i32 {\n\
            var a: [i32; 2] = [1, 2]\n\
            var i = 0\n\
            while (i < 1) {\n\
                bump(&rw a)\n\
                i = i + 1\n\
            }\n\
            return a[0]\n\
        }\n",
    );
    assert_eq!(run.status.code(), Some(9));
}

#[test]
fn builds_index_assign_i32() {
    let run = build_and_run(
        "builds_index_assign_i32",
        "fun main(): i32 {\n\
            var a: [i32; 3] = [1, 2, 3]\n\
            var i = 1\n\
            a[i] = 9\n\
            return a[1]\n\
        }\n",
    );
    assert_eq!(run.status.code(), Some(9));
}

#[test]
fn builds_index_assign_moved_string() {
    let run = build_and_run(
        "builds_index_assign_moved_string",
        "fun main() {\n\
            var a: [String; 2] = [\"a\", \"b\"]\n\
            var s = \"z\"\n\
            a[0] = move s\n\
            println(a[0])\n\
        }\n",
    );
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(stdout_of(&run), "z\n");
}

#[test]
fn builds_array_index_and_slice() {
    let run = build_and_run(
        "builds_array_index_and_slice",
        "fun main(): i32 {\n\
            val a = [10, 20, 30]\n\
            val b = a[0..2]\n\
            return b[1]\n\
        }\n",
    );
    assert_eq!(run.status.code(), Some(20));
}

#[test]
fn build_rejects_returning_string_from_inner_region() {
    let dir = scratch_dir("build_rejects_returning_string_from_inner_region");
    let source = "fun mk(): String {\n    var s = \"esc\"\n    {\n        val x = move s\n        return x\n    }\n}\n\
                  fun main() {\n    println(mk())\n}\n";
    let (build, binary) = bork_build(&dir, source);
    let stderr = String::from_utf8_lossy(&build.stderr);

    assert_eq!(build.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("inner region"),
        "stderr: {stderr}"
    );
    assert!(!binary.exists());
}

#[test]
fn builds_logical_short_circuit() {
    let run = build_and_run(
        "builds_logical_short_circuit",
        "fun side(): i32 { return 1 }\n\
         fun main(): i32 {\n\
            var n: i32 = 0\n\
            if (false && side() == 1) { n = 1 }\n\
            if (true || side() == 1) { return n }\n\
            return 99\n\
        }\n",
    );
    assert_eq!(run.status.code(), Some(0));
}

#[test]
fn builds_while_with_break() {
    let run = build_and_run(
        "builds_while_with_break",
        "fun main(): i32 {\n\
            var i: i32 = 0\n\
            while (i < 10) {\n\
                if (i == 3) { break }\n\
                i = i + 1\n\
            }\n\
            return i\n\
        }\n",
    );
    assert_eq!(run.status.code(), Some(3));
}

#[test]
fn builds_chained_presence_short_circuit_and_single_evaluation() {
    for fail in 0..=3 {
        let source = format!(
            r#"
class Node {{ value: i32 }}
fun source(step: i32, fail: i32): ArenaRef<Node> {{
    println(step)
    if (step == fail) {{ return None }}
    return Node(step)
}}
fun main() {{
    if val (a = source(1, {fail}), b = source(2, {fail}), c = source(3, {fail})) {{
        println(a.value + b.value + c.value)
    }} else {{ println(9) }}
}}
"#
        );
        let run = build_and_run(&format!("chained_short_circuit_{fail}"), &source);
        assert!(run.status.success(), "{:?}", run);
        let expected = match fail {
            0 => "1\n2\n3\n6\n",
            1 => "1\n9\n",
            2 => "1\n2\n9\n",
            _ => "1\n2\n3\n9\n",
        };
        assert_eq!(String::from_utf8_lossy(&run.stdout), expected);
    }
}

#[test]
fn builds_chained_presence_loops_and_owned_results() {
    let run = build_and_run(
        "chained_loops_owned",
        r#"
class Node {
    name: String
    next: ArenaRef<Node>
}
fun main(): i32 {
    val r: ArenaRef<Node> = Node("live")
    if val start = r { start.next = r }
    var n = 0
    while (n < 20) {
        n = n + 1
        if val (a = r, b = a.next) {
            if (n < 19) { continue }
            break
        }
    }
    val text: String = if val (a = r, b = a.next) { b.name } else { "missing" }
    println(text)
    val missing: ArenaRef<Node> = None
    val refs: ArenaRef<Node> = if val (a = r, b = a.next) { b.next } else { missing }
    if val (a = refs, b = a.next) { return n + 23 }
    return 0
}
"#,
    );
    assert_eq!(run.status.code(), Some(42), "{:?}", run);
    assert_eq!(String::from_utf8_lossy(&run.stdout), "live\n");
}

#[test]
fn builds_chained_presence_nested_rhs_and_early_returns() {
    for early in [false, true] {
        let source = format!(
            r#"
class Node {{ value: i32 }}
fun main(): i32 {{
    val r: ArenaRef<Node> = Node(42)
    if val (a = r, b = if ({early}) {{ return 7
 r }} else {{ r }}) {{ return b.value }} else {{ return 0 }}
    return 0
}}
"#
        );
        let run = build_and_run(&format!("chained_rhs_return_{early}"), &source);
        assert_eq!(run.status.code(), Some(if early { 7 } else { 42 }));
    }
}

#[test]
fn builds_chained_presence_releases_partial_pins_before_else() {
    let run = build_and_run(
        "chained_partial_cleanup",
        r#"
class Node { parent: ArenaRef<Node> }
class Holder { saved: ArenaRef<Node> }
fun clear(holder: &Holder): ArenaRef<Node> {
    holder.saved = None
    val missing: ArenaRef<Node> = None
    return missing
}
fun main(): i32 {
    val holder = Holder()
    var child_ref: ArenaRef<Node> = None
    {
        val target = Node()
        holder.saved = target
        child_ref = Node(target)
    }
    // The target's initial root lease ended with the inner scope; holder owns it.
    if val (a = holder.saved, b = clear(&holder)) { return 1 } else {
        if val (child = child_ref, parent = child.parent) { return 2 }
    }
    return 42
}
"#,
    );
    assert_eq!(run.status.code(), Some(42), "{:?}", run);
}

#[test]
fn builds_chained_presence_pin_survives_source_replacement() {
    let run = build_and_run(
        "chained_pin_replacement",
        r#"
class Node { value: i32 }
class Holder { saved: ArenaRef<Node> }
fun make(n: i32): ArenaRef<Node> { return Node(n) }
fun replace(holder: &Holder): ArenaRef<Node> {
    holder.saved = make(2)
    return holder.saved
}
fun main(): i32 {
    val holder = Holder()
    {
        val old = Node(40)
        holder.saved = old
    }
    if val (a = holder.saved, b = replace(&holder)) { return a.value + b.value }
    return 0
}
"#,
    );
    assert_eq!(run.status.code(), Some(42), "{:?}", run);
}

#[test]
fn builds_chained_presence_unwinds_loop_exits_from_each_rhs() {
    for stage in 0..3 {
        for action in ["break", "continue"] {
            let mut values = ["r".to_string(), "r".to_string(), "r".to_string()];
            values[stage] = format!("if (n == 1) {{ {action}\n r }} else {{ r }}");
            let source = format!(
                r#"
class Node {{ value: i32 }}
fun main(): i32 {{
    val r: ArenaRef<Node> = Node(40)
    var n = 0
    while (n < 2) {{
        n = n + 1
        if val (a = {}, b = {}, c = {}) {{ println(c.value) }}
    }}
    return n
}}
"#,
                values[0], values[1], values[2]
            );
            let run = build_and_run(&format!("chained_rhs_{stage}_{action}"), &source);
            assert_eq!(
                run.status.code(),
                Some(if action == "break" { 1 } else { 2 })
            );
            assert_eq!(
                String::from_utf8_lossy(&run.stdout),
                if action == "break" { "" } else { "40\n" }
            );
        }
    }
}

#[test]
fn builds_chained_presence_array_result_survives_guard_cleanup() {
    let run = build_and_run("chained_array_result", r#"
class Node {
    values: [i32; 2]
    next: ArenaRef<Node>
}
fun main(): i32 {
    val r: ArenaRef<Node> = Node([20, 22])
    if val a = r { a.next = r }
    val values: [i32; 2] = if val (a = r, b = a.next) { b.values } else { [0, 0] }
    return values[0] + values[1]
}
"#);
    assert_eq!(run.status.code(), Some(42), "{:?}", run);
}

#[test]
fn builds_presence_values_preserve_surrounding_operands() {
    for (form, guard) in [
        ("single", "if val a = r { 20 } else { 30 }"),
        ("chain", "if val (a = r, b = r) { 20 } else { 30 }"),
        ("when", "when r {\n Some(a) => { 20 }\n None => { 30 }\n}"),
    ] {
        for (present, initializer, want) in [(true, "Node()", 30), (false, "None", 40)] {
            for (context, expression, expected) in [
                ("add", format!("10 + {guard}"), want),
                ("call", format!("add(10, {guard})"), want),
                ("array", format!("[10, {guard}][0]"), 10),
            ] {
                let source = format!("class Node {{}}\nfun add(a: i32, b: i32): i32 {{ return a + b }}\nfun main(): i32 {{\n val r: ArenaRef<Node> = {initializer}\n return {expression}\n}}");
                let run = build_and_run(
                    &format!("presence_operands_{form}_{present}_{context}"),
                    &source,
                );
                assert_eq!(run.status.code(), Some(expected), "{source}\n{run:?}");
            }
        }
    }
}

#[test]
fn builds_fresh_class_result_from_guarded_fields() {
    let run = build_and_run(
        "presence_fresh_class",
        r#"
class Leaf { value: i32 }
class Node { child: Leaf }
fun main(): i32 {
    val r: ArenaRef<Node> = Node(Leaf(42))
    val out = if val (a = r, b = r) {
        val child: &Leaf = a.child
        Leaf(child.value)
    } else { Leaf(0) }
    return out.value
}
"#,
    );
    assert_eq!(run.status.code(), Some(42), "{run:?}");
}

#[test]
fn builds_nested_arena_ref_field_store_without_moving_owner() {
    let run = build_and_run(
        "nested_ref_field_store",
        r#"
class Node { value: i32 }
class Child { next: ArenaRef<Node> }
class Parent { child: Child }
fun main(): i32 {
    var node = Node(42)
    val parent: ArenaRef<Parent> = Parent(Child())
    if val (a = parent, b = parent) {
        a.child.next = node
        if val live = a.child.next { println(live.value) }
    }
    return node.value
}
"#,
    );
    assert_eq!(run.status.code(), Some(42), "{run:?}");
    assert_eq!(String::from_utf8_lossy(&run.stdout), "42\n");
}

#[test]
fn string_index_out_of_bounds_aborts() {
    let dir = scratch_dir("string_index_out_of_bounds_aborts");
    let (build, binary) = bork_build(
        &dir,
        "fun main(): i32 {\n    val s = \"ab\"\n    val i = 2\n    val b: u8 = s[i]\n    return 0\n}\n",
    );
    assert_eq!(build.status.code(), Some(0), "{}", String::from_utf8_lossy(&build.stderr));
    let run = Command::new(&binary).output().unwrap();
    assert_eq!(run.status.signal(), Some(libc_sigabrt()), "out-of-range index must abort, got {:?}", run.status);
}

#[test]
fn string_from_utf8_bad_ranges_abort() {
    let cases = [
        ("negative_start", "0 - 1", "2"),
        ("negative_count", "0", "0 - 1"),
        ("start_past_end", "4", "0"),
        ("count_past_end", "1", "3"),
        ("count_overflow", "1", "2147483647"),
    ];
    for (label, start, count) in cases {
        let dir = scratch_dir(&format!("string_from_utf8_bad_ranges_aborts_{label}"));
        let source = format!(
            "fun main(): i32 {{\n    var b: [u8; 3] = [71, 69, 84]\n    val s = stringFromUtf8(&b, {start}, {count})\n    return 0\n}}\n"
        );
        let (build, binary) = bork_build(&dir, &source);
        assert_eq!(build.status.code(), Some(0), "{label}: {}", String::from_utf8_lossy(&build.stderr));
        let run = Command::new(&binary).output().unwrap();
        assert_eq!(run.status.signal(), Some(libc_sigabrt()), "{label}: bad range must abort, got {:?}", run.status);
    }
}

#[test]
fn builds_generic_function_class_and_method_instances() {
    let run = build_and_run(
        "builds_generic_function_class_and_method_instances",
        "class Pair<A, B> {\n    a: A\n    b: B\n    fun first(): A {\n        return a\n    }\n}\n\
         fun id<T>(x: T): T {\n    return x\n}\n\
         fun main() {\n    val p = Pair(id(1), id(\"s\"))\n    val q = Pair(\"t\", 2)\n    \
         println(p.first())\n    println(p.b)\n    println(q.first())\n    println(q.b)\n}\n",
    );
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(stdout_of(&run), "1\ns\nt\n2\n");
}

#[test]
fn a_generic_program_without_main_is_rejected() {
    let (output, _) = bork_build(&scratch_dir("generic_without_main"), "fun id<T>(x: T): T {\n    return x\n}\n");
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn build_rejects_an_instance_that_makes_an_ill_formed_type() {
    let (output, binary) = bork_build(
        &scratch_dir("ill_formed_instance"),
        "fun g<T>(x: T): ArenaRef<T> {\n    return None\n}\nfun main() {\n    val r = g(1)\n}\n",
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(!binary.exists());
    assert!(String::from_utf8_lossy(&output.stderr).contains("ArenaRef target"));
}

/// Layout of `{ i32 tag, payload.. }` per variant: the arena slot is as big and as aligned as the
/// biggest variant, so mixed-size payloads allocate the same slot (24 bytes, 8-aligned: the `Mixed`
/// variant holds `i8` at 4, `i64` at 8, `i16` at 16) while `Small` alone would need 8.
#[test]
fn enum_slot_is_sized_for_its_biggest_variant() {
    let dir = scratch_dir("enum_slot_layout");
    let source = "enum E {\n    Unit,\n    Small(a: i8),\n    Mixed(a: i8, b: i64, c: i16),\n}\n\
                  fun main() {\n    val a = E.Unit\n    val b = E.Small(1)\n    val c = E.Mixed(1, 2, 3)\n}\n";
    let input = dir.join("main.bork");
    fs::write(&input, source).unwrap();
    let ir = dir.join("main.ll");
    let build = Command::new(env!("CARGO_BIN_EXE_bork"))
        .env("BORK_DUMP_IR", &ir)
        .arg("build")
        .arg("-o")
        .arg(dir.join("main"))
        .arg(&input)
        .output()
        .unwrap();
    assert_eq!(build.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&build.stderr));
    let ir = fs::read_to_string(ir).unwrap();
    let allocs: Vec<&str> = ir.lines().filter(|l| l.contains("call ptr @bork_arena_alloc")).collect();
    assert_eq!(allocs.len(), 3, "{allocs:?}");
    assert!(allocs.iter().all(|l| l.contains("i64 24, i64 8")), "{allocs:?}");
    assert!(ir.contains("store i32 2, ptr %enum.tag"), "tag of the third variant");
}

#[test]
fn moving_an_enum_value_passes_its_handle() {
    let (output, binary) = bork_build(
        &scratch_dir("move_enum"),
        "enum E { A(s: String), B }\nfun main(): i32 {\n    val e = E.A(\"x\")\n    val f = move e\n    when f {\n        A(s) => { return s.length }\n        B => { return 0 }\n    }\n}\n",
    );
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(std::process::Command::new(&binary).status().unwrap().code(), Some(1));
}

#[test]
fn when_over_a_ref_with_some_none_patterns_is_rejected_with_a_hint() {
    let (output, binary) = bork_build(
        &scratch_dir("when_some_none"),
        "class N {\n    v: i32\n    next: ArenaRef<N>\n}\nfun main() {\n    val a = N(1)\n    val r: ArenaRef<N> = a.next\n    when r {\n        None => { }\n        Some(n) => { }\n    }\n}\n",
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(!binary.exists());
    assert!(String::from_utf8_lossy(&output.stderr).contains("use `if val`"));
}

/// Each arm is its own region: a `when` in a loop reuses one arena per iteration instead of
/// growing, and an arm that returns still pops every open arena.
#[test]
fn when_in_a_loop_with_returning_arms_runs() {
    let run = build_and_run(
        "when_in_loop",
        "enum E { A(n: i32), B }\nfun f(e: &E): i32 {\n    when e {\n        A(n) => { return n }\n        B => { }\n    }\n    return 0\n}\n\
         fun main(): i32 {\n    val a = E.A(2)\n    val b = E.B\n    var i = 0\n    var t = 0\n    while (i < 1000) {\n        t = t + f(&a) + f(&b)\n        i = i + 1\n    }\n    println(t)\n    return 0\n}\n",
    );
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(stdout_of(&run), "2000\n");
}

/// Prelude-shaped `Buf<T>` code (#285), built through the library with `unsafe` allowed (user source cannot write it).
fn buf_run(name: &str, main_body: &str) -> std::process::ExitStatus {
    let source = format!(
        "class H {{\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {{\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }}\n}}\n\
         class S {{\n    buf: Buf<i32>\n    n: i32\n\
         unsafe fun get(i: i32): i32 {{\n        val b = this.buf\n        return slotLoad(&b, i)\n    }}\n\
         unsafe fun put(i: i32, v: i32) {{\n        val b = this.buf\n        slotStore(&b, i, v)\n    }}\n\
         unsafe fun grow(c: i32) {{\n        val b = this.buf\n        this.buf = bufGrow(&b, c)\n    }}\n\
         unsafe fun size(): i32 {{\n        return this.buf.cap()\n    }}\n}}\n\
         fun main(): i32 {{\n    unsafe {{\n        val h = H(0)\n        val s = S(h.fresh(2), 0)\n        s.put(0, 40)\n        s.put(1, 2)\n{main_body}\n    }}\n}}\n"
    );
    let dir = scratch_dir(name);
    let binary = dir.join("main");
    let checked = bork::frontend::check_allowing_unsafe(&source);
    assert!(checked.is_ok(), "{name}: {:?}", checked.diagnostics);
    build_or_panic(name, &checked, &binary);
    Command::new(&binary).status().unwrap()
}

fn build_or_panic(name: &str, checked: &bork::frontend::CheckResult, binary: &std::path::Path) {
    if let Err(e) = bork::codegen::build(checked, binary) {
        panic!("{name}: build failed: {}", match e {
            bork::codegen::BuildError::Diagnostics(d) => format!("{d:?}"),
            bork::codegen::BuildError::Toolchain(m) => m,
        });
    }
}

#[test]
fn buf_store_load_grow_and_cap_run() {
    let run = buf_run("buf_ok", "        s.grow(4)\n        s.put(3, s.size())\n        return s.get(0) + s.get(1) + s.get(3) - 4");
    assert_eq!(run.code(), Some(42), "{run:?}");
}

#[test]
fn buf_out_of_range_load_aborts() {
    for (label, body) in [("buf_oob_load", "        return s.get(2)"), ("buf_oob_negative", "        return s.get(0 - 1)"), ("buf_oob_store", "        s.put(2, 1)\n        return 0")] {
        let run = buf_run(label, body);
        assert_eq!(run.signal(), Some(libc_sigabrt()), "{label}: must abort, got {run:?}");
    }
}

#[test]
fn buf_zero_capacity_grows() {
    let run = buf_run("buf_zero_cap", "        val z = S(h.fresh(0), 0)\n        z.grow(1)\n        z.put(0, 5)\n        return z.get(0) + z.size()");
    assert_eq!(run.code(), Some(6), "{run:?}");
}

#[test]
fn buf_grow_to_a_smaller_or_equal_cap_aborts() {
    for (label, c) in [("buf_grow_smaller", 1), ("buf_grow_equal", 2)] {
        let run = buf_run(label, &format!("        s.grow({c})\n        return 0"));
        assert_eq!(run.signal(), Some(libc_sigabrt()), "{label}: must abort, got {run:?}");
    }
}

#[test]
fn buf_explicit_abort_and_negative_alloc_abort() {
    let run = buf_run("buf_abort", "        abort()\n        return 0");
    assert_eq!(run.signal(), Some(libc_sigabrt()), "{run:?}");
    let run = buf_run("buf_alloc_negative", "        val b = h.fresh(0 - 1)\n        return 0");
    assert_eq!(run.signal(), Some(libc_sigabrt()), "{run:?}");
}

/// `Buf<T>?` is an `Option<Buf<T>>` like any other enum payload: it builds and runs (#351), it is not a codegen panic.
#[test]
fn nullable_buf_builds_and_runs() {
    let source = "unsafe fun f(b: Buf<i32>?): i32 {\n    return 1\n}\nfun main(): i32 {\n    unsafe {\n        return f(None)\n    }\n}\n";
    let checked = bork::frontend::check_allowing_unsafe(source);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let binary = scratch_dir("buf_nullable").join("main");
    build_or_panic("buf_nullable", &checked, &binary);
    assert_eq!(Command::new(&binary).status().unwrap().code(), Some(1));
}

#[test]
fn issues_a_b_e_build_and_run() {
    let cases = [
        (
            "issue_a_clean",
            "class Node { id: i32 }\nfun read(f: () -> i32): i32 { return f() }\nfun mk(): () -> i32 { return { -> 1 } }\nfun main(): i32 { val a: ArenaRef<Node> = Node(1)\n val f = mk()\n println(read(f))\n return 0 }\n",
            "1\n",
        ),
        (
            "issue_b_field_ref",
            "class Node { id: i32 }\nclass R { r: ArenaRef<Node> }\nfun id(a: ArenaRef<Node>): i32 { return 1 }\nfun main(): i32 { val a: ArenaRef<Node> = Node(8)\n val other: ArenaRef<Node> = Node(1)\n val x = R(a)\n val k = x.r\n println(id(k))\n return 0 }\n",
            "1\n",
        ),
        (
            "issue_e_sibling_sink",
            "class Node { id: i32 }\nclass H { r: ArenaRef<Node> }\nfun mk(): H { val a: ArenaRef<Node> = Node(1)\n val b: ArenaRef<Node> = Node(2)\n val h0 = H(a)\n val x = H(b)\n return h0 }\nfun main(): i32 { val h = mk()\n println(h.r?.id ?: 0)\n return 0 }\n",
            "1\n",
        ),
        (
            "pr491_n_q1_direct",
            "class Node { id: i32 }\nclass H { cb: () -> i32 }\nclass P { v: i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n val r = P(x + 2)\n return p.v + q.v + r.v }\nfun wrap(h: H): () -> i32 { return move (h) { -> h.cb() } }\nfun mk(): () -> i32 { val a: ArenaRef<Node> = Node(8)\n val g = move (a) { -> a?.id ?: 0 }\n val h = H(g)\n return wrap(h) }\nfun main(): i32 { val f = mk()\n val z = noise(3)\n println(f())\n return 0 }\n",
            "8\n",
        ),
        (
            "pr491_n_q2_opaque",
            "class Node { id: i32 }\nclass Box { r: ArenaRef<Node> }\nclass H { cb: () -> i32 }\nclass P { v: i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n val r = P(x + 2)\n return p.v + q.v + r.v }\nfun wrap(h: H): () -> i32 { return move (h) { -> h.cb() } }\nfun mk(): () -> i32 { val a: ArenaRef<Node> = Node(8)\n val o = Box(a)\n val g = move (o) { -> o.r?.id ?: 0 }\n val h = H(g)\n return wrap(h) }\nfun main(): i32 { val f = mk()\n val z = noise(3)\n println(f())\n return 0 }\n",
            "8\n",
        ),
        (
            "pr491_s3_wrap_plain",
            "class P { v: i32 }\nclass H { cb: () -> i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n val r = P(x + 2)\n return p.v + q.v + r.v }\nfun wrap(h: H): () -> i32 { return move (h) { -> h.cb() } }\nfun mk(): () -> i32 { val p = P(7)\n val g: () -> i32 = move (p) { -> p.v }\n val h = H(g)\n return wrap(h) }\nfun main(): i32 { val f = mk()\n println(noise(3))\n println(f())\n return 0 }\n",
            "12\n7\n",
        ),
        (
            "pr491_k2_inline_ref",
            "class Node { id: i32 }\nclass H { cb: () -> i32 }\nclass P { v: i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n return p.v + q.v }\nfun wrap(h: H): () -> i32 { return move (h) { -> h.cb() } }\nfun mk(): () -> i32 { val a: ArenaRef<Node> = Node(8)\n return wrap(H(move (a) { -> a?.id ?: 0 })) }\nfun main(): i32 { val f = mk()\n val z = noise(3)\n println(f())\n return 0 }\n",
            "8\n",
        ),
        (
            "pr491_p1_twice_and_loop",
            "class Node { id: i32 }\nclass H { cb: () -> i32 }\nfun read(f: () -> i32): i32 { return f() }\nfun main(): i32 { val k: ArenaRef<Node> = Node(8)\n val g: () -> i32 = move (k) { -> k?.id ?: 0 }\n val h1 = H(g)\n val h2 = H({ -> 1 })\n println(read(h2.cb))\n println(read(h2.cb))\n var i = 0\n while (i < 2) { println(read(h2.cb))\n i = i + 1 }\n val z = { -> 3 }\n println(z())\n println(read(h2.cb))\n return 0 }\n",
            "1\n1\n1\n1\n3\n1\n",
        ),
        (
            "pr491_p2_p3_field_after_calls",
            "class Node { id: i32 }\nclass Box { r: ArenaRef<Node> }\nfun read(f: () -> i32): i32 { return f() }\nfun id(a: ArenaRef<Node>): i32 { return a?.id ?: 0 }\nfun mk(a: ArenaRef<Node>): i32 { val b = Box(a)\n return b.r?.id ?: 0 }\nfun main(): i32 { val a: ArenaRef<Node> = Node(8)\n val other: ArenaRef<Node> = Node(1)\n val x = Box(a)\n println(read({ -> 3 }))\n println(mk(a))\n val k = x.r\n println(id(k))\n println(id(x.r))\n return 0 }\n",
            "3\n8\n8\n8\n",
        ),
        (
            "pr491_f3_opaque_holder",
            "class Node { id: i32 }\nclass Box { r: ArenaRef<Node> }\nclass H { cb: () -> i32 }\nfun rh(h: H): i32 { return h.cb() }\nfun main(): i32 { val k: ArenaRef<Node> = Node(8)\n val b = Box(k)\n val g: () -> i32 = move (b) { -> b.r?.id ?: 0 }\n val h = H(g)\n println(rh(h))\n return 0 }\n",
            "8\n",
        ),
        (
            "pr491_e4_local_holder",
            "class Node { id: i32 }\nclass H { cb: () -> i32 }\nclass P { v: i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n return p.v + q.v }\nfun mk(a: ArenaRef<Node>): () -> i32 { return move (a) { -> a?.id ?: 0 } }\nfun go(): H { val a: ArenaRef<Node> = Node(8)\n var i = 0\n while (true) { val f = mk(a)\n if (i == 2) { return H(f) }\n i = i + 1 }\n return H({ -> 0 }) }\nfun main(): i32 { val h = go()\n val z = noise(3)\n println(h.cb())\n return 0 }\n",
            "8\n",
        ),
    ];
    for (name, src, expected) in cases {
        let dir = scratch_dir(name);
        let (build, binary) = bork_build(&dir, src);
        assert_eq!(build.status.code(), Some(0), "{name}: {}", String::from_utf8_lossy(&build.stderr));
        let out = Command::new(&binary).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{name}");
    }
}

#[test]
fn returned_wrapper_expressions_allocate_in_result_sink() {
    let source = r#"
class P { n: i32 }
class A { x: P }
fun churn(k: i32): i32 {
    val a = A(P(k))
    val b: A? = Some(A(P(k + 1)))
    val c = A(P(k + 2))
    return k
}
fun spin() {
    var i = 0
    while (i < 200) {
        churn(i + 7000)
        i = i + 1
    }
}
fun make_elvis(o: A?): A { return o ?: A(P(17)) }
fun make_elvis_some(o: A?): A? { return Some(o ?: A(P(18))) }
fun make_local_elvis(o: A?): A {
    val a = o ?: A(P(19))
    return a
}
fun make_if(c: bool): A {
    return if (c) { A(P(20)) } else { A(P(21)) }
}
fun make_match(x: i32): A {
    return when x {
        0 => { A(P(22)) }
        _ => { A(P(23)) }
    }
}
fun main(): i32 {
    val none: A? = None
    val r1 = make_elvis(none)
    spin()
    println(r1.x.n)

    val r2 = make_elvis_some(none)
    spin()
    when r2 {
        Some(a) => { println(a.x.n) }
        None => { println(0 - 1) }
    }

    val r3 = make_local_elvis(none)
    spin()
    println(r3.x.n)

    val r4 = make_if(true)
    spin()
    println(r4.x.n)

    val r5 = make_match(0)
    spin()
    println(r5.x.n)
    return 0
}
"#;
    let dir = scratch_dir("returned_wrapper_expressions_allocate_in_result_sink");
    let src_path = dir.join("main.bork");
    std::fs::write(&src_path, source).unwrap();
    let mir_out = Command::new(env!("CARGO_BIN_EXE_bork"))
        .args(["build", "--emit-mir", src_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(mir_out.status.code(), Some(0), "{}", String::from_utf8_lossy(&mir_out.stderr));
    let mir = String::from_utf8_lossy(&mir_out.stdout);
    for fn_name in ["make_elvis", "make_elvis_some", "make_local_elvis", "make_if", "make_match"] {
        let start = mir.find(&format!("fn {fn_name} ")).unwrap_or_else(|| panic!("missing fn {fn_name}"));
        let body = &mir[start..];
        let end = body[1..].find("\nfn ").map_or(body.len(), |i| i + 1);
        let body = &body[..end];
        assert!(
            body.contains("in result_sink") || body.contains("register_strong_root result_sink"),
            "{fn_name} must allocate in result_sink or a dynamic arena rooted in result_sink:\n{body}"
        );
        assert!(!body.contains("in current"), "{fn_name} must not allocate returned value in current:\n{body}");
    }

    let (build, binary) = bork_build(&dir, source);
    assert_eq!(build.status.code(), Some(0), "{}", String::from_utf8_lossy(&build.stderr));
    let out = Command::new(&binary).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "17\n18\n19\n20\n22\n");
}

#[test]
fn pr491_r2_end_to_end_matrix() {
    let cases = [
        (
            "r2_sk_objfield",
            "class Node { id: i32 }\nclass H { cb: () -> i32 }\nclass P { v: i32 }\nclass K { f: () -> i32 }\nfun noise(x: i32): i32 { val p = P(x)\n return p.v }\nfun wrap(h: H): () -> i32 { return move (h) { -> h.cb() } }\nfun mk(): K { val a: ArenaRef<Node> = Node(8)\n val g = move (a) { -> a?.id ?: 0 }\n val h = H(g)\n return K(wrap(h)) }\nfun main(): i32 { val f = mk()\n val z = noise(3)\n println(f.f())\n return 0 }\n",
            "8\n",
        ),
        (
            "r2_sk_wraph",
            "class Node { id: i32 }\nclass H { cb: () -> i32 }\nclass P { v: i32 }\nfun noise(x: i32): i32 { val p = P(x)\n return p.v }\nfun wh(h: H): H { return H(move (h) { -> h.cb() }) }\nfun mk(): H { val p = P(7)\n val g: () -> i32 = move (p) { -> p.v }\n val h = H(g)\n return wh(h) }\nfun main(): i32 { val f = mk()\n val z = noise(3)\n println(f.cb())\n return 0 }\n",
            "7\n",
        ),
        (
            "r2_fr_ret_ref",
            "class Node { id: i32 }\nclass Box { r: ArenaRef<Node> }\nfun id(a: ArenaRef<Node>): i32 { return a?.id ?: 0 }\nfun main(): i32 { val a: ArenaRef<Node> = Node(8)\n val b: ArenaRef<Node> = Node(1)\n var x = Box(a)\n val put = { -> x.r = b }\n put()\n println(id(x.r))\n return 0 }\n",
            "1\n",
        ),
        (
            "r2_fo_ret_ref",
            "class Node { id: i32 }\nclass Box { r: ArenaRef<Node> }\nclass O { b: Box }\nfun id(a: ArenaRef<Node>): i32 { return a?.id ?: 0 }\nfun main(): i32 { val a: ArenaRef<Node> = Node(8)\n val b: ArenaRef<Node> = Node(1)\n val r1 = Box(a)\n val r2 = Box(b)\n var o = O(r1)\n val put = { -> o.b = move r2 }\n put()\n println(id(o.b.r))\n return 0 }\n",
            "1\n",
        ),
        (
            "r2_fp_holder_and_param",
            "class Node { id: i32 }\nclass H { cb: () -> i32 }\nclass OH { h: H }\nfun rh(h: H): i32 { return h.cb() }\nfun mkh(): H { return H({ -> 1 }) }\nfun go(h: H): i32 { val n: ArenaRef<Node> = Node(9)\n val o = OH(h)\n return rh(o.h) + (n?.id ?: 0) }\nfun main(): i32 { val n: ArenaRef<Node> = Node(9)\n val o = OH(mkh())\n println(rh(o.h) + (n?.id ?: 0))\n println(go(H({ -> 1 })))\n return 0 }\n",
            "10\n10\n",
        ),
        (
            "r2_fp_captured_box_param",
            "class Node { id: i32 }\nclass Box { r: ArenaRef<Node> }\nfun read(f: () -> i32): i32 { return f() }\nfun go(b: Box): i32 { val n: ArenaRef<Node> = Node(9)\n val g = move (b) { -> b.r?.id ?: 0 }\n return read(g) + (n?.id ?: 0) }\nfun main(): i32 { val a: ArenaRef<Node> = Node(2)\n println(go(Box(a)))\n return 0 }\n",
            "11\n",
        ),
        (
            "r2_esroot_after",
            "class Node { id: i32 }\nclass Box { r: ArenaRef<Node> }\nclass O { b: Box }\nfun id(a: ArenaRef<Node>): i32 { return a?.id ?: 0 }\nfun main(): i32 { val a: ArenaRef<Node> = Node(8)\n val b: ArenaRef<Node> = Node(1)\n val x = Box(a)\n val src = O(x)\n val o = O(Box(None))\n val oa = o\n val w = move (o, b) { -> o.b.r = b\n 0 }\n val put = move (w) { -> w() }\n oa.b = src.b\n val n = put()\n println(id(x.r))\n return 0 }\n",
            "1\n",
        ),
        (
            "r2_d2_separate_arg",
            "class Node { id: i32 }\nfun take(f: () -> i32, r: ArenaRef<Node>): i32 { return f() + (r?.id ?: 0) }\nfun main(): i32 { val a: ArenaRef<Node> = Node(7)\n val b: ArenaRef<Node> = Node(8)\n val g: () -> i32 = move (a) { -> a?.id ?: 0 }\n println(take(g, b))\n return 0 }\n",
            "15\n",
        ),
        (
            "r3_scalar_loop_fields",
            "class P { v: i32\n f: bool\n d: f64 }\nfun mk_i(x: i32): () -> i32 { return move (x) { -> x } }\nfun mk_b(b: bool): () -> i32 { return move (b) { -> if (b) { 1 } else { 0 } } }\nfun mk_cl(): () -> i32 {\n var i = 0\n while (true) {\n  val p = P(7, true, 1.5)\n  if (i == 2) { return mk_i(p.v) }\n  i = i + 1\n }\n return { -> 0 } }\nfun mk_cb(): () -> i32 {\n var i = 0\n while (true) {\n  val p = P(7, true, 1.5)\n  if (i == 2) { return mk_b(p.f) }\n  i = i + 1\n }\n return { -> 0 } }\nfun main(): i32 {\n val f1 = mk_cl()\n val f2 = mk_cb()\n println(f1() + f2())\n println(f1())\n return 0 }\n",
            "8\n7\n",
        ),
        (
            "r3_param_write_fresh",
            "class Node { id: i32 }\nclass H { cb: () -> i32 }\nclass OH { h: H }\nfun read(f: () -> i32): i32 { return f() }\nfun go(p: OH): i32 {\n val n: ArenaRef<Node> = Node(9)\n p.h = H({ -> 1 })\n val fresh = OH(H({ -> 2 }))\n return read(fresh.h.cb) + (n?.id ?: 0) }\nfun main(): i32 { println(go(OH(H({ -> 0 }))))\n return 0 }\n",
            "11\n",
        ),
        (
            "r3_vec_closure_ret",
            "class P { v: i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n return p.v + q.v }\nfun mk(): Vec<() -> i32> { val p = P(7)\n var v: Vec<() -> i32> = vecNew()\n v.push(move (p) { -> p.v })\n return v }\nfun main(): i32 { val v = mk()\n val z = noise(3)\n val f = v[0]\n println(f())\n return 0 }\n",
            "7\n",
        ),
        (
            "r3_vec_closure_local_wrap",
            "class Node { id: i32 }\nclass P { v: i32 }\nclass Q { v: i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n return p.v + q.v }\nfun mk(): Vec<() -> i32> { val p = P(7)\n val q = Q(99)\n val n: ArenaRef<Node> = Node(5)\n val g: () -> i32 = move (p) { -> p.v }\n var v: Vec<() -> i32> = vecNew()\n v.push(move (g) { -> g() })\n println(q.v + (n?.id ?: 0))\n return v }\nfun main(): i32 { val v = mk()\n val z = noise(3)\n val f = v[0]\n println(f())\n return 0 }\n",
            "104\n7\n",
        ),
        (
            "r3_vec_closure_alias_wrap",
            "class P { v: i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n return p.v + q.v }\nfun mk(): Vec<() -> i32> { val p = P(7)\n val g: () -> i32 = move (p) { -> p.v }\n val g2 = move g\n var v: Vec<() -> i32> = vecNew()\n v.push(move (g2) { -> g2() })\n return v }\nfun main(): i32 { val v = mk()\n val z = noise(3)\n val f = v[0]\n println(f())\n return 0 }\n",
            "7\n",
        ),
        (
            "r3_vec_closure_set_direct",
            "class Node { id: i32 }\nclass P { v: i32 }\nclass Q { v: i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n return p.v + q.v }\nfun mk(): Vec<() -> i32> { val p = P(7)\n val q = Q(99)\n val n: ArenaRef<Node> = Node(5)\n var v: Vec<() -> i32> = vecNew()\n v.push({ -> 0 })\n v.set(0, move (p) { -> p.v })\n println(q.v + (n?.id ?: 0))\n return v }\nfun main(): i32 { val v = mk()\n val z = noise(3)\n val f = v[0]\n println(f())\n return 0 }\n",
            "104\n7\n",
        ),
        (
            "r3_vec_closure_set_local_wrap",
            "class P { v: i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n return p.v + q.v }\nfun mk(): Vec<() -> i32> { val p = P(7)\n val g: () -> i32 = move (p) { -> p.v }\n var v: Vec<() -> i32> = vecNew()\n v.push({ -> 0 })\n v.set(0, move (g) { -> g() })\n return v }\nfun main(): i32 { val v = mk()\n val z = noise(3)\n val f = v[0]\n println(f())\n return 0 }\n",
            "7\n",
        ),
        (
            "r3_vec_closure_call_wrap",
            "class P { v: i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n return p.v + q.v }\nfun mk_cl(p: P): () -> i32 { return move (p) { -> p.v } }\nfun mk(): Vec<() -> i32> { val p = P(7)\n val g = mk_cl(p)\n var v: Vec<() -> i32> = vecNew()\n v.push(move (g) { -> g() })\n return v }\nfun main(): i32 { val v = mk()\n val z = noise(3)\n val f = v[0]\n println(f())\n return 0 }\n",
            "7\n",
        ),
        (
            "r3_shadow_holder",
            "class P { v: i32 }\nclass H { cb: () -> i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n return p.v + q.v }\nfun wrap(h: H): () -> i32 { return move (h) { -> h.cb() } }\nfun mk(): () -> i32 {\n val h = H({ -> 1 })\n {\n  val p = P(7)\n  val g: () -> i32 = move (p) { -> p.v }\n  val h = H(g)\n  return wrap(h)\n }\n}\nfun main(): i32 { val f = mk()\n val z = noise(3)\n println(f())\n return 0 }\n",
            "7\n",
        ),
    ];
    for (name, src, expected) in cases {
        let dir = scratch_dir(name);
        let (build, binary) = bork_build(&dir, src);
        assert_eq!(build.status.code(), Some(0), "{name}: {}", String::from_utf8_lossy(&build.stderr));
        let out = Command::new(&binary).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{name}");
    }

    // Transitional Option B in #629 (#573 PR 4/5); mandatory placement fix tracked in #630 (next PR before PR 5/5).
    // Keep the two cases distinct:
    // - `r3_arenaref_holder`: original source that ran cleanly (`7\n`) in its top-level `main()` context (`result_sink == r0`),
    //   temporarily and conservatively refused here as an accepted precision loss until #630 lands.
    // - `r3_arenaref_holder_if_assign_uaf`: variant calling `mk()` inside `if (true)` that exposed the pre-existing UAF on
    //   `50badcd3` (`RUN_RC=134`, `UnusedInPool` at `h.cb()`), now safely refused until #630 fixes placement.
    let transitional_r3_refusals = [
        (
            "r3_arenaref_holder",
            "class P { v: i32 }\nclass H { cb: () -> i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n return p.v + q.v }\nfun wrap_r(r: ArenaRef<H>): () -> i32 { return move (r) { -> if val h = r { h.cb() } else { 0 } } }\nfun mk(): () -> i32 {\n val p = P(7)\n val g: () -> i32 = move (p) { -> p.v }\n val r: ArenaRef<H> = H(g)\n return wrap_r(r) }\nfun main(): i32 { val f = mk()\n val z = noise(3)\n println(f())\n return 0 }\n",
            "7\n",
            "accepted temporary precision loss (previously passed at top-level main where result_sink == r0); restore target stdout 7\\n in #630",
        ),
        (
            "r3_arenaref_holder_if_assign_uaf",
            "class P { v: i32 }\nclass H { cb: () -> i32 }\nfun noise(x: i32): i32 { val p = P(x)\n val q = P(x + 1)\n return p.v + q.v }\nfun wrap_r(r: ArenaRef<H>): () -> i32 { return move (r) { -> if val h = r { h.cb() } else { 0 } } }\nfun mk(): () -> i32 {\n val p = P(7)\n val g: () -> i32 = move (p) { -> p.v }\n val r: ArenaRef<H> = H(g)\n return wrap_r(r) }\nfun main(): i32 {\n var f: () -> i32 = { -> 0 }\n if (true) {\n  val tmp = mk()\n  f = move tmp\n }\n val z = noise(3)\n println(f())\n return 0 }\n",
            "7\n",
            "pre-existing UAF on 50badcd3 (RUN_RC=134 UnusedInPool at h.cb()); safely refused in #629, fix to target stdout 7\\n in #630",
        ),
    ];
    for (name, src, target_stdout, why) in transitional_r3_refusals {
        let dir = scratch_dir(name);
        let (build, _binary) = bork_build(&dir, src);
        let stderr = String::from_utf8_lossy(&build.stderr);
        assert_eq!(build.status.code(), Some(1), "{name} ({why}; target={target_stdout:?}): {stderr}");
        assert!(
            stderr.contains("error: codegen: this closure needs something that is freed before the value that stores it")
                && stderr.contains("note: a closure environment cannot outlive the location where it is stored")
                && !stderr.to_lowercase().contains("internal error"),
            "{name} ({why}; target={target_stdout:?}) unexpected diagnostic: {stderr}"
        );
    }

    // Verify MIR placement for Vec closure variants: captured `P` and capturing closures outlive `mk`,
    // while unrelated `Q` stays in `current` and unrelated `ArenaRef<Node>` stays `scoped=true`.
    for name in ["r3_vec_closure_local_wrap", "r3_vec_closure_set_direct"] {
        let src = cases.iter().find(|(n, _, _)| *n == name).unwrap().1;
        let dir = scratch_dir(&format!("{name}_mir"));
        let src_path = dir.join("main.bork");
        std::fs::write(&src_path, src).unwrap();
        let mir_out = Command::new(env!("CARGO_BIN_EXE_bork"))
            .args(["build", "--emit-mir", src_path.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(mir_out.status.code(), Some(0), "{name}: {}", String::from_utf8_lossy(&mir_out.stderr));
        let mir = String::from_utf8_lossy(&mir_out.stdout);
        let start = mir.find("fn mk ").unwrap_or_else(|| panic!("{name}: missing fn mk"));
        let body = &mir[start..];
        let end = body[1..].find("\nfn ").map_or(body.len(), |i| i + 1);
        let body = &body[..end];
        assert!(body.contains("parent=root scoped=false"), "{name}: expected hoisted result arena:\n{body}");
        assert!(body.contains("alloc Object { class: \"P\" } in fresh"), "{name}: P must be hoisted:\n{body}");
        assert!(body.contains("alloc Object { class: \"Q\" } in current"), "{name}: unrelated Q must stay in current:\n{body}");
        assert!(body.contains("parent=current scoped=true"), "{name}: unrelated Node arena must stay scoped:\n{body}");
        assert!(body.contains("in result_sink"), "{name}: capturing closure must live in result_sink:\n{body}");
    }

    // Capturing closures passed directly as a local, alias, or call result into `Vec.push` / `Vec.set`
    // are rejected by `typeck::expr::vec::check_stored_closure` with a user diagnostic.
    let rejected_vec = [
        (
            "r3_vec_reject_local_push",
            "class P { v: i32 }\nfun mk(): Vec<() -> i32> { val p = P(7)\n val g: () -> i32 = move (p) { -> p.v }\n var v: Vec<() -> i32> = vecNew()\n v.push(move g)\n return v }\nfun main(): i32 { return 0 }\n",
        ),
        (
            "r3_vec_reject_alias_push",
            "class P { v: i32 }\nfun mk(): Vec<() -> i32> { val p = P(7)\n val g: () -> i32 = move (p) { -> p.v }\n val g2 = move g\n var v: Vec<() -> i32> = vecNew()\n v.push(move g2)\n return v }\nfun main(): i32 { return 0 }\n",
        ),
        (
            "r3_vec_reject_local_set",
            "class P { v: i32 }\nfun mk(): Vec<() -> i32> { val p = P(7)\n val g: () -> i32 = move (p) { -> p.v }\n var v: Vec<() -> i32> = vecNew()\n v.push({ -> 0 })\n v.set(0, move g)\n return v }\nfun main(): i32 { return 0 }\n",
        ),
        (
            "r3_vec_reject_call_push",
            "class P { v: i32 }\nfun mk_cl(p: P): () -> i32 { return move (p) { -> p.v } }\nfun mk(): Vec<() -> i32> { val p = P(7)\n var v: Vec<() -> i32> = vecNew()\n v.push(mk_cl(p))\n return v }\nfun main(): i32 { return 0 }\n",
        ),
    ];
    for (name, src) in rejected_vec {
        let dir = scratch_dir(name);
        let (build, _) = bork_build(&dir, src);
        assert_ne!(build.status.code(), Some(0), "{name}: expected rejection");
        let stderr = String::from_utf8_lossy(&build.stderr);
        assert!(
            stderr.contains("a closure that captures can only be pushed into a `Vec` as a closure literal on a named vector"),
            "{name}: unexpected diagnostic: {stderr}"
        );
    }
}

#[test]
fn vec_row_if_push_and_set_do_not_hoist_copied_string_buffer() {
    // Plain `class Row { name: String }` is not a valid `Vec` element in Bork; verify the diagnostic,
    // then exercise the valid `Vec<ArenaRef<Row>>` and `Vec<Ref<Row>>` forms (plus `Vec<String>`)
    // end-to-end through the real frontend, monomorphizer, MIR builder, and codegen.
    let plain_row_src = "class Row { name: String }\nfun mk(flag: bool): Vec<Row> {\n val s = concat(\"he\", \"llo\")\n var v: Vec<Row> = vecNew()\n v.push(if (flag) { Row(s) } else { Row(\"world\") })\n return v }\nfun main(): i32 { return 0 }\n";
    let dir = scratch_dir("vec_row_plain_rejected");
    let (build, _) = bork_build(&dir, plain_row_src);
    assert_ne!(build.status.code(), Some(0), "plain Vec<Row> should be rejected");
    let stderr = String::from_utf8_lossy(&build.stderr);
    assert!(
        stderr.contains("`Vec` element must be a Copy type, a non-null `String`, an `ArenaRef<T>`, a `Ref<T>` or an `Fn` function type, got `Row`"),
        "unexpected plain Vec<Row> diagnostic: {stderr}"
    );

    let cases = [
        (
            "vec_arenaref_row_if_push",
            "class Row { name: String }\nfun noise(): i32 { val z = concat(\"xx\", \"yy\")\n println(z)\n return 1 }\nfun mk(flag: bool): Vec<ArenaRef<Row>> {\n val s = concat(\"he\", \"llo\")\n var v: Vec<ArenaRef<Row>> = vecNew()\n v.push(if (flag) { Row(s) } else { Row(\"world\") })\n return v }\nfun main(): i32 {\n val v1 = mk(true)\n val v2 = mk(false)\n val z = noise()\n println(v1[0]?.name ?: \"\")\n println(v2[0]?.name ?: \"\")\n return 0 }\n",
            "xxyy\nhello\nworld\n",
            true,
        ),
        (
            "vec_arenaref_row_if_set",
            "class Row { name: String }\nfun noise(): i32 { val z = concat(\"xx\", \"yy\")\n println(z)\n return 1 }\nfun mk(flag: bool): Vec<ArenaRef<Row>> {\n val s = concat(\"he\", \"llo\")\n var v: Vec<ArenaRef<Row>> = vecNew()\n v.push(Row(\"init\"))\n v.set(0, if (flag) { Row(s) } else { Row(\"world\") })\n return v }\nfun main(): i32 {\n val v1 = mk(true)\n val v2 = mk(false)\n val z = noise()\n println(v1[0]?.name ?: \"\")\n println(v2[0]?.name ?: \"\")\n return 0 }\n",
            "xxyy\nhello\nworld\n",
            true,
        ),
        (
            "vec_ref_row_if_push",
            "class Row { name: String }\nfun noise(): i32 { val z = concat(\"xx\", \"yy\")\n println(z)\n return 1 }\nfun mk(flag: bool): Vec<Ref<Row>> {\n val s = concat(\"he\", \"llo\")\n var v: Vec<Ref<Row>> = vecNew()\n v.push(if (flag) { Row(s) } else { Row(\"world\") })\n return v }\nfun main(): i32 {\n val v1 = mk(true)\n val v2 = mk(false)\n val z = noise()\n println(v1[0]?.name ?: \"\")\n println(v2[0]?.name ?: \"\")\n return 0 }\n",
            "xxyy\nhello\nworld\n",
            true,
        ),
        (
            "vec_string_if_push",
            "fun noise(): i32 { val z = concat(\"xx\", \"yy\")\n println(z)\n return 1 }\nfun mk(flag: bool): Vec<String> {\n val s = concat(\"he\", \"llo\")\n var v: Vec<String> = vecNew()\n v.push(if (flag) { s } else { \"world\" })\n return v }\nfun main(): i32 {\n val v1 = mk(true)\n val v2 = mk(false)\n val z = noise()\n println(v1[0])\n println(v2[0])\n return 0 }\n",
            "xxyy\nhello\nworld\n",
            false,
        ),
        (
            "vec_string_if_set",
            "fun noise(): i32 { val z = concat(\"xx\", \"yy\")\n println(z)\n return 1 }\nfun mk(flag: bool): Vec<String> {\n val s = concat(\"he\", \"llo\")\n var v: Vec<String> = vecNew()\n v.push(\"init\")\n v.set(0, if (flag) { s } else { \"world\" })\n return v }\nfun main(): i32 {\n val v1 = mk(true)\n val v2 = mk(false)\n val z = noise()\n println(v1[0])\n println(v2[0])\n return 0 }\n",
            "xxyy\nhello\nworld\n",
            false,
        ),
    ];

    for (name, src, expected, check_row_copy) in cases {
        let dir = scratch_dir(name);
        let src_path = dir.join("main.bork");
        std::fs::write(&src_path, src).unwrap();
        let mir_out = Command::new(env!("CARGO_BIN_EXE_bork"))
            .args(["build", "--emit-mir", src_path.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(mir_out.status.code(), Some(0), "{name}: {}", String::from_utf8_lossy(&mir_out.stderr));
        let mir = String::from_utf8_lossy(&mir_out.stdout);
        let start = mir.find("fn mk ").unwrap_or_else(|| panic!("{name}: missing fn mk"));
        let body = &mir[start..];
        let end = body[1..].find("\nfn ").map_or(body.len(), |i| i + 1);
        let body = &body[..end];
        assert!(
            body.contains("intrinsic Concat(\"he\", \"llo\") in current"),
            "{name}: source String buffer must stay in current (not hoisted to result_sink):\n{body}"
        );
        if check_row_copy {
            let s_local = body
                .lines()
                .find(|l| l.contains("// label \"s\": String decl"))
                .and_then(|l| l.trim().split(" = ").next())
                .unwrap_or_else(|| panic!("{name}: missing decl for s in:\n{body}"));
            let branch_copy = body
                .lines()
                .find(|l| l.trim().contains(&format!("= copy_into {s_local} in fresh")))
                .unwrap_or_else(|| panic!("{name}: missing copy_into {s_local} in fresh arena for Row(s) branch:\n{body}"));
            let arena = branch_copy
                .rsplit(" in ")
                .next()
                .unwrap()
                .trim();
            assert!(
                body.contains(&format!("alloc Object {{ class: \"Row\" }} in {arena}")),
                "{name}: Row(s) branch must allocate Row in {arena} (the same fresh arena as copy_into {s_local}):\n{body}"
            );
            // Make sure the Row(s) allocation is inside the `if`-then branch (`region_enter r1`), not `Row("init")`.
            let then_start = body.find("region_enter r1").unwrap_or_else(|| panic!("{name}: missing then region r1:\n{body}"));
            let then_end = body[then_start..].find("region_exit r1").map_or(body.len(), |i| then_start + i);
            let then_body = &body[then_start..then_end];
            assert!(
                then_body.contains(&format!("alloc Object {{ class: \"Row\" }} in {arena}"))
                    && then_body.contains(&format!("= copy_into {s_local} in {arena}")),
                "{name}: Row(s) alloc and copy_into {s_local} in {arena} must be inside then-branch r1:\n{then_body}"
            );
        }
        let (build, binary) = bork_build(&dir, src);
        assert_eq!(build.status.code(), Some(0), "{name}: {}", String::from_utf8_lossy(&build.stderr));
        let out = Command::new(&binary).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{name}");
    }

    // Nested callable calls inside returned constructs in a loop (`return H(wrap(h))`, `return Some(H(wrap(h)))`)
    // must be rejected cleanly by `escape.rs` ownership checking instead of hitting `Conf` ICE or dangling.
    for (name, src) in [
        (
            "loop_nested_H_wrap_h",
            "class H { cb: () -> i32 }\nclass P { v: i32 }\nfun wrap(h: H): () -> i32 { return move (h) { -> h.cb() } }\nfun mk(): H {\n var i = 0\n while (true) {\n  val p = P(7)\n  val g: () -> i32 = move (p) { -> p.v }\n  val h = H(g)\n  if (i == 2) { return H(wrap(h)) }\n  i = i + 1\n }\n return H({ -> 0 }) }\nfun main(): i32 { val h = mk()\n println(h.cb())\n return 0 }\n",
        ),
        (
            "loop_nested_Some_H_wrap_h",
            "class H { cb: () -> i32 }\nclass P { v: i32 }\nfun wrap(h: H): () -> i32 { return move (h) { -> h.cb() } }\nfun mk(): H? {\n var i = 0\n while (true) {\n  val p = P(7)\n  val g: () -> i32 = move (p) { -> p.v }\n  val h = H(g)\n  if (i == 2) { return Some(H(wrap(h))) }\n  i = i + 1\n }\n return None }\nfun main(): i32 { val opt = mk()\n return 0 }\n",
        ),
    ] {
        let dir = scratch_dir(name);
        let (build, _) = bork_build(&dir, src);
        assert_ne!(build.status.code(), Some(0), "{name}: expected ownership rejection");
        let stderr = String::from_utf8_lossy(&build.stderr);
        assert!(
            stderr.contains("error: ownership:") && stderr.contains("inner region"),
            "{name}: expected clean ownership inner-region diagnostic, got: {stderr}"
        );
    }

    // Confirming checks for PR #491 review items 2A (returned Vec aliases/calls) and 2B (closure field projections).
    let ok_2a = [
        (
            "vec_alias_wrap_call_churn",
            "class P { v: i32 }\nfun noise(x: i32): i32 {\n val p = P(x)\n val q = P(x + 1)\n val r = P(x + 2)\n val s = P(x + 3)\n val g = move (p, q) { -> p.v + q.v }\n return g() + r.v + s.v }\nfun wrap(v: Vec<() -> i32>): Vec<() -> i32> { return move v }\nfun mk(): Vec<() -> i32> {\n val p = P(7)\n var v: Vec<() -> i32> = vecNew()\n v.push(move (p) { -> p.v })\n return wrap(move v) }\nfun main(): i32 {\n val v = mk()\n var i = 0\n var sum = 0\n while (i < 50) {\n  sum = sum + noise(i)\n  i = i + 1\n }\n val f = v[0]\n println(f())\n return 0 }\n",
            "7\n",
        ),
        (
            "vec_alias_assign_from_churn",
            "class P { v: i32 }\nfun noise(x: i32): i32 {\n val p = P(x)\n val q = P(x + 1)\n val r = P(x + 2)\n val s = P(x + 3)\n val g = move (p, q) { -> p.v + q.v }\n return g() + r.v + s.v }\nfun mk(): Vec<() -> i32> {\n val p = P(7)\n var v: Vec<() -> i32> = vecNew()\n v.push(move (p) { -> p.v })\n var w: Vec<() -> i32> = vecNew()\n w = move v\n return w }\nfun main(): i32 {\n val v = mk()\n var i = 0\n var sum = 0\n while (i < 50) {\n  sum = sum + noise(i)\n  i = i + 1\n }\n val f = v[0]\n println(f())\n return 0 }\n",
            "7\n",
        ),
    ];
    for (name, src, expected) in ok_2a {
        let dir = scratch_dir(name);
        let (build, binary) = bork_build(&dir, src);
        assert_eq!(build.status.code(), Some(0), "{name}: {}", String::from_utf8_lossy(&build.stderr));
        let out = Command::new(&binary).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{name}");
    }

    let rejected_2ab = [
        (
            "vec_move_alias_rejected",
            "class P { v: i32 }\nfun mk(): Vec<() -> i32> {\n val p = P(7)\n var v: Vec<() -> i32> = vecNew()\n v.push(move (p) { -> p.v })\n val w = move v\n return w }\nfun main(): i32 { return 0 }\n",
            "error: ownership: returning a `Vec<()->i32>` whose bytes live in an inner region is not supported",
        ),
        (
            "vec_copy_alias_rejected",
            "class P { v: i32 }\nfun mk(): Vec<() -> i32> {\n val p = P(7)\n var v: Vec<() -> i32> = vecNew()\n v.push(move (p) { -> p.v })\n val w = v\n return w }\nfun main(): i32 { return 0 }\n",
            "error: ownership: use `move v` to transfer ownership",
        ),
        (
            "holder_proj_direct_rejected",
            "class P { v: i32 }\nclass Holder { cl: () -> i32 }\nfun mk(): () -> i32 {\n val p = P(7)\n val holder = Holder(move (p) { -> p.v })\n return holder.cl }\nfun main(): i32 { return 0 }\n",
            "error: ownership: returning a `()->i32` whose bytes live in an inner region is not supported",
        ),
        (
            "holder_proj_local_rejected",
            "class P { v: i32 }\nclass Holder { cl: () -> i32 }\nfun mk(): () -> i32 {\n val p = P(7)\n val holder = Holder(move (p) { -> p.v })\n val g = holder.cl\n return g }\nfun main(): i32 { return 0 }\n",
            "error: ownership: returning a `()->i32` whose bytes live in an inner region is not supported",
        ),
    ];
    for (name, src, expected_msg) in rejected_2ab {
        let dir = scratch_dir(name);
        let (build, _) = bork_build(&dir, src);
        assert_ne!(build.status.code(), Some(0), "{name}: expected rejection");
        let stderr = String::from_utf8_lossy(&build.stderr);
        assert!(stderr.contains(expected_msg), "{name}: expected {expected_msg:?}, got: {stderr}");
    }
}
