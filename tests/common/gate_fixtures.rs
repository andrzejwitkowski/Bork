//! Source fixtures of the executable-gate precision cases (#440), shared by the gate test crates.

// `H` has no `Buf` field on purpose: passing a buffer-holding object to a call is a `buf_leaves` leak, which would reject
// the wrappers before the all-return ownership check these fixtures target.
fn buf_program(extra_funs: &str, body: &str) -> String {
    format!(
        "class H {{\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {{\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }}\n}}\n\
class S {{\n    buf: Buf<i32>\n    n: i32\n}}\n{extra_funs}fun main(): i32 {{\n    unsafe {{\n        val h = H(0)\n{body}\n        return 0\n    }}\n}}\n"
    )
}

/// `wrap` returns the buffer `H.fresh` allocated in `h`'s arena.
pub fn case3_wrapper() -> String {
    buf_program("unsafe fun wrap(h: H): Buf<i32> {\n    return h.fresh(2)\n}\n", "        val s = S(wrap(h), 0)")
}

/// `even`/`odd` call each other; both bottom out in `h.fresh`.
pub fn case3_mutual_recursion() -> String {
    let funs = "unsafe fun even(h: H, n: i32): Buf<i32> {\n    if (n > 0) { return odd(h, n - 1) }\n    return h.fresh(2)\n}\n\
unsafe fun odd(h: H, n: i32): Buf<i32> {\n    if (n > 0) { return even(h, n - 1) }\n    return h.fresh(3)\n}\n";
    buf_program(funs, "        val s = S(even(h, 2), 0)")
}

/// One return is `h`'s fresh buffer, the other a buffer of unknown owner.
pub fn case3_mixed_returns() -> String {
    let funs = "unsafe fun maybe(h: H, n: i32): Buf<i32> {\n    if (n > 0) { return h.fresh(2) }\n    return bufEmpty::<i32>()\n}\n";
    buf_program(funs, "        val s = S(maybe(h, 1), 0)")
}

/// Both returns are proven, but owned by different parameter arenas.
pub fn case3_conflicting_owners() -> String {
    let funs = "unsafe fun pick(a: H, b: H, flag: bool): Buf<i32> {\n    if (flag) { return a.fresh(1) }\n    return b.fresh(2)\n}\n";
    buf_program(funs, "        val k = H(0)\n        val s = S(pick(h, k, true), 0)")
}

/// Names of every body the production pipeline builds for `src` (monomorphization emits only reachable callees).
pub fn body_names(src: &str) -> Vec<String> {
    let mut result = bork::frontend::check_allowing_unsafe(src);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut result.tcx, &report).expect("monomorphizes");
    bork::mir::build::build_program(&mono, &result.tcx).expect("builds").into_iter().map(|b| b.name).collect()
}

const NESTED_CLASSES: &str = "class Node { value: i32 }\nclass Child { next: ArenaRef<Node> }\nclass Parent { child: Child }\n";

/// A `Conf` proof through a class-valued field (`a.child.next = node`) that needs the field-owner fact of `parent.child`.
pub const NESTED: &str = "class Node { value: i32 }\nclass Child { next: ArenaRef<Node> }\nclass Parent { child: Child }\n\
fun main(): i32 {\n    var node = Node(42)\n    val parent: ArenaRef<Parent> = Parent(Child())\n    if val (a = parent, b = parent) {\n        a.child.next = node\n        if val live = a.child.next { println(live.value) }\n    }\n    return node.value\n}\n";

/// `NESTED` with `funs` declared and `touch(parent)` (or `call`) right before the observed store.
fn nested_with_call(funs: &str, call: &str) -> String {
    NESTED.replace("fun main(): i32 {", &format!("{funs}fun main(): i32 {{")).replace("    if val (a = parent, b = parent) {", &format!("    {call}\n    if val (a = parent, b = parent) {{"))
}

/// `NESTED` with a second `Parent` field `n: i32`, constructed as `Parent(Child(), 0)`.
fn max_parent(funs: &str, call: &str) -> String {
    nested_with_call(funs, call).replace("class Parent { child: Child }", "class Parent {\n    child: Child\n    n: i32\n}").replace("Parent(Child())", "Parent(Child(), 0)")
}

const TOUCH_N: &str = "fun touch(p: ArenaRef<Parent>) {\n    if val (x = p) { x.n = 1 }\n}\n";
const TOUCH_CHILD: &str = "fun touch(p: ArenaRef<Parent>) {\n    if val (x = p) { x.child = Child() }\n}\n";
const TOUCH_FRESH: &str = "class Box { n: i32 }\nfun touch(p: ArenaRef<Parent>) {\n    val b = Box(0)\n    b.n = 1\n}\n";

/// #440 case 1: `touch` writes nothing.
pub fn case1_pure_call() -> String {
    nested_with_call("fun touch(p: ArenaRef<Parent>) { }\n", "touch(parent)")
}

/// `touch` writes `Parent.n` of the object its argument names.
pub fn case1_argument_write() -> String {
    max_parent(TOUCH_N, "touch(parent)")
}

pub fn case1_argument_write_callee_only() -> String {
    format!("{NESTED_CLASSES}{TOUCH_N}fun main(): i32 {{\n    val p: ArenaRef<Parent> = Parent(Child(), 0)\n    touch(p)\n    return 0\n}}\n")
        .replace("class Parent { child: Child }", "class Parent {\n    child: Child\n    n: i32\n}")
}

/// `touch` replaces the class-valued `child` the caller's `Conf` proof reads.
pub fn case1_argument_write_child() -> String {
    nested_with_call(TOUCH_CHILD, "touch(parent)")
}

pub fn case1_argument_write_child_callee_only() -> String {
    format!("{NESTED_CLASSES}{TOUCH_CHILD}fun main(): i32 {{\n    val p: ArenaRef<Parent> = Parent(Child())\n    touch(p)\n    return 0\n}}\n")
}

/// `touch` writes a field of a `Box` it allocated itself (conservative per-callee policy).
pub fn case1_fresh_write() -> String {
    nested_with_call(TOUCH_FRESH, "touch(parent)")
}

pub fn case1_fresh_write_callee_only() -> String {
    format!("{NESTED_CLASSES}{TOUCH_FRESH}fun main(): i32 {{\n    touch(Parent(Child()))\n    return 0\n}}\n")
}

/// `relay` writes nothing itself; its callee `touch` writes `Parent.n` through the argument.
pub fn case1_wrapper_argument_write() -> String {
    max_parent(&format!("{TOUCH_N}fun relay(p: ArenaRef<Parent>) {{\n    touch(p)\n}}\n"), "relay(parent)")
}
