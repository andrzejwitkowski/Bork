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

/// #440 case 2: the `Parent` site runs once per iteration; the observed store uses the object of this iteration.
pub fn case2_loop_site() -> String {
    format!("{NESTED_CLASSES}fun main(): i32 {{\n    var node = Node(42)\n    var i = 0\n    while (i < 2) {{\n        val parent: ArenaRef<Parent> = Parent(Child())\n        if val (a = parent, b = parent) {{\n            a.child.next = node\n        }}\n        i = i + 1\n    }}\n    return node.value\n}}\n")
}

/// `case2_loop_site` with `escaped` (a `Parent` of another site before the loop) reassigned to the iteration's object and
/// used after the loop. Rejected, but not only for identity: the loop's region exits drop every field-owner fact, so the
/// identity half of this negative is proven at MIR/state level (`an_object_used_after_the_loop_has_no_iteration_identity`).
pub fn case2_after_loop() -> String {
    format!("{NESTED_CLASSES}fun main(): i32 {{\n    var node = Node(42)\n    var escaped: ArenaRef<Parent> = Parent(Child())\n    var i = 0\n    while (i < 2) {{\n        val parent: ArenaRef<Parent> = Parent(Child())\n        if val (a = parent, b = parent) {{\n            a.child.next = node\n        }}\n        escaped = parent\n        i = i + 1\n    }}\n    if val (x = escaped) {{\n        x.child.next = node\n    }}\n    return node.value\n}}\n")
}

/// #440 case 4: `H.run` grows a local loaded from `this.buf`, then hands `other.buf` (`read` true: reads its capacity) on.
fn case4(other_class: &str, read: bool) -> String {
    let other = if other_class == "Other" { "class Other {\n    n: i32\n    buf: Buf<i32>\n}\n" } else { "" };
    let (arg, decl) = if other_class == "Other" { ("o", "        val o = Other(0, bufEmpty::<i32>())\n") } else { ("h", "") };
    let tail = if read { "other.buf.cap()" } else { "this.take(other.buf)" };
    format!(
        "{other}class H {{\n    n: i32\n    buf: Buf<i32>\n    unsafe fun take(x: Buf<i32>): i32 {{\n        return x.cap()\n    }}\n    unsafe fun run(other: {other_class}): i32 {{\n        this.buf = bufAlloc::<i32>(arenaOf(this), 1)\n        val local = this.buf\n        val grown = bufGrow(&local, 2)\n        return {tail}\n    }}\n}}\n\
fun main(): i32 {{\n    unsafe {{\n        val h = H(0, bufEmpty::<i32>())\n{decl}        return h.run({arg})\n    }}\n}}\n"
    )
}

/// `Other.buf` has the index of `H.buf` but is another class's field: growing `this.buf` does not consume it.
pub fn case4_other_class() -> String {
    case4("Other", false)
}

pub fn case4_other_class_read() -> String {
    case4("Other", true)
}

/// `other` is an `H` (here `h` itself): `other.buf` may be the grown `this.buf`.
pub fn case4_same_class_alias() -> String {
    case4("H", false)
}

/// `case4_other_class` with `other.buf` loaded into a local before the grow and read after it: the local names another class's
/// field, so the relocation candidate marking (`may_alias` by alias class) must leave it live.
pub fn case4_other_class_local() -> String {
    case4_other_class().replace("        val local = this.buf\n", "        val ol = other.buf\n        val local = this.buf\n").replace("return this.take(other.buf)", "return ol.cap()")
}

/// #440 case 5: `H.run` grows a local copy of `this.scratch`, then reads `this.child.buf` (`Child.buf`, another field).
/// `grown` and `read` replace the grown place and the read; the literal `bufGrow(&this.scratch, 4)` is a frontend error (#449).
fn case5(grown: &str, read: &str) -> String {
    format!(
        "class Child {{\n    buf: Buf<i32>\n}}\nclass H {{\n    n: i32\n    scratch: Buf<i32>\n    child: Child\n    unsafe fun run(): i32 {{\n        val c = this.child\n        val s = {grown}\n        val grown = bufGrow(&s, 4)\n        return {read}.cap()\n    }}\n}}\n\
fun main(): i32 {{\n    unsafe {{\n        val h = H(0, bufEmpty::<i32>(), Child(bufEmpty::<i32>()))\n        return h.run()\n    }}\n}}\n"
    )
}

pub fn case5_nested() -> String {
    case5("this.scratch", "this.child.buf")
}

/// Growing through the holder alias `c.buf` consumes `Child.buf`, so the read through `this.child.buf` is rejected.
pub fn case5_alias_then_nested() -> String {
    case5("c.buf", "this.child.buf")
}

/// Growing through `this.child.buf` consumes `Child.buf`, so the read through the holder alias `c.buf` is rejected.
pub fn case5_nested_then_alias() -> String {
    case5("this.child.buf", "c.buf")
}

/// #440 case 5, ownership proven: `Child.run` grows a local copy of its own `this.buf` (as `case4` does), then reads `read`
/// (`h.child.buf` is the nested path of the same `Child.buf` alias class, `h.scratch` another class's field).
pub fn case5_owned_grow(read: &str) -> String {
    format!(
        "class H {{\n    n: i32\n    scratch: Buf<i32>\n    child: Child\n}}\nclass Child {{\n    buf: Buf<i32>\n    unsafe fun run(h: H): i32 {{\n        this.buf = bufAlloc::<i32>(arenaOf(this), 1)\n        val local = this.buf\n        val grown = bufGrow(&local, 2)\n        return {read}.cap()\n    }}\n}}\n\
fun main(): i32 {{\n    unsafe {{\n        val h = H(0, bufEmpty::<i32>(), Child(bufEmpty::<i32>()))\n        return h.child.run(h)\n    }}\n}}\n"
    )
}

/// #440 holder redefinition before the relocation. The frontend has no reassignable reference local, so the program names the
/// holder `x` (`val x = this`) and the emission test edits the production MIR to redefine `x` to `other` between the load of
/// `x.buf` and the grow of the loaded local. `H.fresh` allocates in its receiver's arena, so the store stays owned in both forms.
pub fn holder_redefined_before_relocation(copy_local: bool) -> String {
    let (copy, src) = if copy_local { ("        val copy = tmp\n", "copy") } else { ("", "tmp") };
    format!(
        "class H {{\n    n: i32\n    buf: Buf<i32>\n    unsafe fun fresh(cap: i32): Buf<i32> {{\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }}\n    unsafe fun run(other: H): i32 {{\n        this.buf = this.fresh(1)\n        val x = this\n        val tmp = x.buf\n{copy}        val grown = bufGrow(&{src}, 2)\n        x.buf = x.fresh(1)\n        return this.buf.cap()\n    }}\n}}\n\
fun main(): i32 {{\n    unsafe {{\n        val h = H(0, bufEmpty::<i32>())\n        val o = H(0, bufEmpty::<i32>())\n        return h.run(o)\n    }}\n}}\n"
    )
}

/// #426.4: both arenas are created again on every iteration, owner first. `LOOP_CONTROL` has no counted root.
pub const LOOP_ROOT: &str = r#"class Kid { id: i32 }
class Holder { field: Ref<Kid> }
fun main(): i32 {
    var i = 0
    while (i < 3) {
        val b = Holder(Kid(i))
        val r: Ref<Holder> = b
        i = i + 1
    }
    return i
}
"#;
pub const LOOP_CONTROL: &str = r#"class Kid { id: i32 }
class Holder { field: Ref<Kid> }
fun main(): i32 {
    var i = 0
    while (i < 3) {
        val a = Kid(i)
        val b = Holder(a)
        val r: Ref<Holder> = b
        i = i + 1
    }
    return i
}
"#;
