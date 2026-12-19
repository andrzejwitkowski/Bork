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

/// `relay` writes nothing itself; its callee `touch` replaces the class-valued `Parent.child` field (#489).
pub fn case1_wrapper_argument_write_child() -> String {
    nested_with_call(&format!("{TOUCH_CHILD}fun relay(p: ArenaRef<Parent>) {{\n    touch(p)\n}}\n"), "relay(parent)")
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

// ---- #467 C1: a callee that hands an argument's storage back (`Forwarded`) ----

/// `H.same` returns its argument; `H` has no `Buf` field so passing it is no `buf_leaves` leak.
fn forward_program(extra_methods: &str, extra_funs: &str, body: &str) -> String {
    format!(
        "class H {{\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {{\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }}\n\
    unsafe fun same(b: Buf<i32>): Buf<i32> {{\n        return b\n    }}\n{extra_methods}}}\n\
class S {{\n    buf: Buf<i32>\n    other: Buf<i32>\n    n: i32\n}}\n{extra_funs}fun main(): i32 {{\n    unsafe {{\n        val h = H(0)\n{body}\n        return 0\n    }}\n}}\n"
    )
}

/// `b` forwards `a` (arena of `h`) through a call whose receiver `h2` lives in another arena; `h.write(b)` (owner required) is still
/// accepted. `{recv}` is the receiver of the write.
pub fn forward_foreign_receiver(recv: &str) -> String {
    format!(
        "class H {{\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<String> {{\n        return bufAlloc::<String>(arenaOf(this), cap)\n    }}\n\
    unsafe fun same(b: Buf<String>): Buf<String> {{\n        return b\n    }}\n\
    unsafe fun write(b: Buf<String>) {{\n        slotStore(&b, 0, \"x\")\n    }}\n}}\n\
fun main(): i32 {{\n    unsafe {{\n        val h = H(0)\n        val a = h.fresh(2)\n        if (true) {{\n            val h2 = H(0)\n            val b = h2.same(a)\n            {recv}.write(b)\n        }}\n        return 0\n    }}\n}}\n"
    )
}

/// The forwarded result may be published once.
pub fn forward() -> String {
    forward_program("", "", "        val a = h.fresh(2)\n        val b = h.same(a)\n        val s = S(b, bufEmpty::<i32>(), 0)")
}

/// `b` is `a`'s storage, which `bufGrow` relocates before `b.cap()`.
pub fn forward_after() -> String {
    let run = "    unsafe fun run(): i32 {\n        val a = this.fresh(2)\n        val b = this.same(a)\n        val grown = bufGrow(&a, 4)\n        return b.cap()\n    }\n";
    forward_program(run, "", "        val r = h.run()")
}

/// `body` runs in `H.run` (`bufGrow` is only allowed in a method), called from `main`.
fn forward_run(body: &str) -> String {
    forward_program(&format!("    unsafe fun run(): i32 {{\n{body}        return 0\n    }}\n"), "", "        val r = h.run()")
}

/// An alias made before the grow is rejected, whichever path (`H.run` or a second call) reads it.
pub fn forward_copies() -> String {
    forward_run("        val a = this.fresh(2)\n        val b = this.same(a)\n        val c = this.same(a)\n        val grown = bufGrow(&a, 4)\n        val k = c.cap()\n")
}

/// `b` and `c` are two forwarded copies of `a`; `a` is grown, then `{used}` is read.
pub fn forward_two_copies(used: &str) -> String {
    forward_run(&format!("        val a = this.fresh(2)\n        val b = this.same(a)\n        val c = this.same(a)\n        val grown = bufGrow(&a, 4)\n        val k = {used}.cap()\n"))
}

/// A wrapper over `same`: `Entry(1)` of `wrap` is the forwarded storage.
pub fn forward_wrapper() -> String {
    let wrap = "    unsafe fun wrap(b: Buf<i32>): Buf<i32> {\n        return this.same(b)\n    }\n";
    forward_program(wrap, "", "        val a = h.fresh(2)\n        val b = h.wrap(a)\n        val s = S(b, bufEmpty::<i32>(), 0)")
}

/// A copy of the parameter keeps its `Entry`; the first publication is fine, a second one of `a` is not.
pub fn forward_copy_param(second_publication: bool) -> String {
    let cp = "    unsafe fun cp(b: Buf<i32>): Buf<i32> {\n        val c = b\n        return c\n    }\n";
    let second = if second_publication { "\n        val t = S(a, bufEmpty::<i32>(), 0)" } else { "" };
    forward_program(cp, "", &format!("        val a = h.fresh(2)\n        val b = h.cp(a)\n        val s = S(b, bufEmpty::<i32>(), 0){second}"))
}

/// Two fresh buffers and a forward of the first: growing the second leaves the forwarded one valid.
pub fn forward_independent() -> String {
    forward_run("        val a = this.fresh(2)\n        val c = this.fresh(3)\n        val b = this.same(a)\n        val grown = bufGrow(&c, 4)\n        val k = b.cap()\n")
}

/// `b` is forwarded `a`: the first publication of `b` is fine, the second of `a` is not.
pub fn forward_publish(second_publication: bool) -> String {
    let second = if second_publication { "\n        val t = S(a, bufEmpty::<i32>(), 0)" } else { "" };
    forward_program("", "", &format!("        val a = h.fresh(2)\n        val b = h.same(a)\n        val s = S(b, bufEmpty::<i32>(), 0){second}"))
}

/// A forwarded `y` through a wrapper that swaps its parameters: `swap(x, y)` returns `x`.
pub fn forward_entry_remapping(publish: &str) -> String {
    let pick = "    unsafe fun pick(x: Buf<i32>, y: Buf<i32>): Buf<i32> {\n        return y\n    }\n    unsafe fun swap(x: Buf<i32>, y: Buf<i32>): Buf<i32> {\n        return this.pick(y, x)\n    }\n";
    forward_program(pick, "", &format!("        val a = h.fresh(2)\n        val c = h.fresh(3)\n        val r = h.swap(a, c)\n        val s = S(r, bufEmpty::<i32>(), 0)\n{publish}"))
}

/// A relocated argument forwarded: the result must not become live again.
pub fn forward_effect_interaction() -> String {
    forward_run("        val a = this.fresh(2)\n        val grown = bufGrow(&a, 4)\n        val b = this.same(a)\n        val k = b.cap()\n")
}

/// A field's storage forwarded: growing the copy kills the `S.buf` class only, `S.other` stays readable.
pub fn forward_field(read: &str) -> String {
    format!(
        "class S {{\n    buf: Buf<i32>\n    other: Buf<i32>\n    n: i32\n    unsafe fun same(b: Buf<i32>): Buf<i32> {{\n        return b\n    }}\n\
    unsafe fun run(): i32 {{\n        this.buf = bufAlloc::<i32>(arenaOf(this), 1)\n        this.other = bufAlloc::<i32>(arenaOf(this), 1)\n        val b = this.same(this.buf)\n        val grown = bufGrow(&b, 4)\n        return {read}.cap()\n    }}\n}}\n\
fun main(): i32 {{\n    unsafe {{\n        val s = S(bufEmpty::<i32>(), bufEmpty::<i32>(), 0)\n        return s.run()\n    }}\n}}\n"
    )
}

/// A receiver that holds a `Buf` is passed to a forwarding wrapper: the object leaks its buffer, so `wrap` has no summary.
pub fn forward_holder_receiver() -> String {
    "class H {\n    n: i32\n    held: Buf<i32>\n    unsafe fun same(b: Buf<i32>): Buf<i32> {\n        return b\n    }\n    unsafe fun fresh(cap: i32): Buf<i32> {\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }\n}\n\
class S {\n    buf: Buf<i32>\n    n: i32\n}\n\
unsafe fun wrap(h: H, b: Buf<i32>): Buf<i32> {\n    return h.same(b)\n}\n\
fun main(): i32 {\n    unsafe {\n        val h = H(0, bufEmpty::<i32>())\n        val a = h.fresh(2)\n        val s = S(wrap(h, a), 0)\n        return 0\n    }\n}\n"
        .to_string()
}

/// `SegBuf` through a wrapper: the forwarded storage is published once, a second publication of the argument is not.
pub fn seg_forward_wrapper(second_publication: bool) -> String {
    let second = if second_publication { "\n        val t = Seg(a)" } else { "" };
    format!(
        "class Node {{\n    id: i32\n}}\nclass Seg {{\n    segs: SegBuf<ArenaRef<Node>>\n}}\n\
class H {{\n    n: i32\n    unsafe fun mk(): SegBuf<ArenaRef<Node>> {{\n        val e = segEmpty::<ArenaRef<Node>>()\n        return segGrow(&e)\n    }}\n    unsafe fun same(b: SegBuf<ArenaRef<Node>>): SegBuf<ArenaRef<Node>> {{\n        return b\n    }}\n\
    unsafe fun wrap(b: SegBuf<ArenaRef<Node>>): SegBuf<ArenaRef<Node>> {{\n        return this.same(b)\n    }}\n}}\n\
fun main(): i32 {{\n    unsafe {{\n        val h = H(0)\n        val a = h.mk()\n        val b = h.wrap(a)\n        val s = Seg(b){second}\n        return 0\n    }}\n}}\n"
    )
}

/// For MIR edits only (`a = same(a)` is not expressible: ownership rejects it): `b = h.same(a)`, then `a` is stored. The test
/// retargets the call's destination to `a`.
pub fn forward_dest_is_argument(relocate_first: bool) -> String {
    if relocate_first {
        forward_run("        val a = this.fresh(2)\n        val grown = bufGrow(&a, 4)\n        this.same(a)\n        val k = a.cap()\n")
    } else {
        forward_program("", "", "        val a = h.fresh(2)\n        h.same(a)\n        val s = S(a, bufEmpty::<i32>(), 0)")
    }
}

// ---- #467 C2: owner requirements through calls ----

/// `H` with the helpers every owner fixture shares. `expand` grows its argument in the receiver's arena (`AllowEmpty`), `write` stores
/// into a slot of it (`Strict`), `dispatch` does one or the other. Argument positions: `this` is 0, `b` is 1.
const OWNER_HEAD: &str = "class H {\n    n: i32\n\
    unsafe fun fresh(cap: i32): Buf<String> {\n        return bufAlloc::<String>(arenaOf(this), cap)\n    }\n\
    unsafe fun expand(b: Buf<String>): Buf<String> {\n        return bufGrow(&b, 8)\n    }\n\
    unsafe fun extend(b: Buf<String>): Buf<String> {\n        return bufGrow(&b, 8)\n    }\n\
    unsafe fun write(b: Buf<String>) {\n        slotStore(&b, 0, \"x\")\n    }\n\
    unsafe fun dispatch(b: Buf<String>, flag: bool) {\n        if (flag) {\n            this.expand(b)\n        } else {\n            this.write(b)\n        }\n    }\n\
    unsafe fun dispatch_rev(b: Buf<String>, flag: bool) {\n        if (flag) {\n            this.write(b)\n        } else {\n            this.expand(b)\n        }\n    }\n";

/// `H` plus `run(flag)` with `run_body` as its body, and a `main` that calls it.
fn owner_program(run_body: &str) -> String {
    format!("{OWNER_HEAD}    unsafe fun run(flag: bool): i32 {{\n{run_body}        return 0\n    }}\n}}\nfun main(): i32 {{\n    unsafe {{\n        val h = H(0)\n        return h.run(true)\n    }}\n}}\n")
}

/// An empty buffer grown in the receiver's arena.
pub fn empty_grow() -> String {
    owner_program("        val b = bufEmpty::<String>()\n        this.expand(b)\n")
}

/// An owned buffer handed to `dispatch`, which grows or writes it.
pub fn owned_mixed() -> String {
    owner_program("        val b = this.fresh(2)\n        this.dispatch(b, flag)\n")
}

/// An empty buffer handed to `dispatch`, which may write it: `Strict` rejects it. `reversed` swaps the branches of `dispatch`.
pub fn empty_mixed(reversed: bool) -> String {
    let call = if reversed { "dispatch_rev" } else { "dispatch" };
    owner_program(&format!("        val b = bufEmpty::<String>()\n        this.{call}(b, flag)\n"))
}

/// A buffer that is empty on one path and owned on the other: the joined owner is the known one, the storage is not.
pub fn joined_mixed() -> String {
    owner_program("        var b = bufEmpty::<String>()\n        if (flag) {\n            b = this.fresh(2)\n        }\n        this.dispatch(move b, flag)\n")
}

/// Two allocations of the same arena joined, then grown.
pub fn joined_same_arena_grow() -> String {
    owner_program("        var b = this.fresh(1)\n        if (flag) {\n            b = this.fresh(2)\n        }\n        val g = bufGrow(&b, 4)\n")
}

/// Allocations of two parameters' arenas joined, then grown: nothing says they are one arena.
pub fn joined_different_arena_grow() -> String {
    let src = owner_program("        var b = this.fresh(1)\n        if (flag) {\n            b = other.fresh(2)\n        }\n        val g = bufGrow(&b, 4)\n");
    src.replace("unsafe fun run(flag: bool): i32", "unsafe fun run(flag: bool, other: H): i32").replace("return h.run(true)", "val k = H(0)\n        return h.run(true, k)")
}

/// A buffer `expand` relocated is used afterwards (`wrapper` hands the call through another function).
pub fn after(through_wrapper: bool) -> String {
    let call = if through_wrapper { "this.relay(b)" } else { "this.expand(b)" };
    let src = owner_program(&format!("        val b = this.fresh(2)\n        {call}\n        val k = b.cap()\n"));
    src.replacen("unsafe fun write(", "    unsafe fun relay(b: Buf<String>): Buf<String> {\n        return this.expand(b)\n    }\n    unsafe fun write(", 1)
}

/// A buffer of one region's arena grown in another's: provably two arenas.
pub fn cross() -> String {
    format!("{OWNER_HEAD}}}\nfun main(): i32 {{\n    unsafe {{\n        val a = H(0)\n        val b = a.fresh(2)\n        if (true) {{\n            val c = H(0)\n            val g = c.extend(b)\n        }}\n        return 0\n    }}\n}}\n")
}

/// C3 for `SegGrow`: a segmented buffer of `a`'s arena grown by `extend` of `recv`: `a` (the owner) or `c` (another region's arena).
pub fn seg_cross(recv: &str) -> String {
    format!(
        "class Node {{\n    id: i32\n}}\nclass H {{\n    n: i32\n    unsafe fun mk(): SegBuf<ArenaRef<Node>> {{\n        val e = segEmpty::<ArenaRef<Node>>()\n        return segGrow(&e)\n    }}\n\
    unsafe fun extend(b: SegBuf<ArenaRef<Node>>): SegBuf<ArenaRef<Node>> {{\n        return segGrow(&b)\n    }}\n}}\n\
fun main(): i32 {{\n    unsafe {{\n        val a = H(0)\n        val b = a.mk()\n        if (true) {{\n            val c = H(0)\n            val g = {recv}.extend(b)\n        }}\n        return 0\n    }}\n}}\n"
    )
}

/// A requirement the body cannot export: it calls itself, so it has no summary.
pub fn recursive_owner_requirement() -> String {
    owner_program("        val b = this.fresh(2)\n        this.again(b, 2)\n").replacen("unsafe fun write(", "    unsafe fun again(b: Buf<String>, n: i32) {\n        if (n > 0) {\n            this.again(b, n - 1)\n        } else {\n            val g = bufGrow(&b, 4)\n        }\n    }\n    unsafe fun write(", 1)
}

/// A body whose every path aborts has no normal return, so its contract cannot be exported.
pub fn no_return_owner_requirement() -> String {
    owner_program("        val b = this.fresh(2)\n        this.never(b)\n").replacen("unsafe fun write(", "unsafe fun never(b: Buf<String>) {\n        val g = bufGrow(&b, 4)\n        abort()\n    }\n    unsafe fun write(", 1)
}

/// The same through two functions that call each other.
pub fn mutual_recursive_owner_requirement() -> String {
    owner_program("        val b = this.fresh(2)\n        this.ping(b, 2)\n").replacen("unsafe fun write(", "    unsafe fun ping(b: Buf<String>, n: i32) {\n        if (n > 0) {\n            this.pong(b, n - 1)\n        } else {\n            val g = bufGrow(&b, 4)\n        }\n    }\n    unsafe fun pong(b: Buf<String>, n: i32) {\n        this.ping(b, n)\n    }\n    unsafe fun write(", 1)
}

// ---- #467 C2: growth through fields ----

/// `F` holds a buffer. `grow` grows it and stores it back (`Rebound`), `lose` grows it and keeps no new storage (`Unknown`), `peek`
/// only reads it, `mk` grows a buffer of its own.
const FIELD_HEAD: &str = "class F {\n    buf: Buf<i32>\n    n: i32\n\
    unsafe fun init() {\n        this.buf = bufAlloc::<i32>(arenaOf(this), 2)\n    }\n\
    unsafe fun grow() {\n        val o = this.buf\n        this.buf = bufGrow(&o, 8)\n    }\n\
    unsafe fun grow_n(): i32 {\n        val o = this.buf\n        this.buf = bufGrow(&o, 8)\n        return 1\n    }\n\
    unsafe fun maybe(flag: bool) {\n        if (flag) {\n            this.grow()\n        }\n    }\n\
    unsafe fun lose() {\n        val o = this.buf\n        val g = bufGrow(&o, 8)\n    }\n\
    unsafe fun peek(): i32 {\n        return this.buf.cap()\n    }\n    unsafe fun wrap_unit() {\n        this.grow()\n    }\n    unsafe fun wrap_scalar(): i32 {\n        return this.grow_n()\n    }\n    unsafe fun wrap_mk(): Buf<i32> {\n        return this.mk()\n    }\n    unsafe fun rec(n: i32) {\n        if (n > 0) {\n            this.rec(n - 1)\n        }\n    }\n\
    unsafe fun mk(): Buf<i32> {\n        val b = bufAlloc::<i32>(arenaOf(this), 1)\n        return bufGrow(&b, 4)\n    }\n";

fn field_program(run_body: &str) -> String {
    format!("{FIELD_HEAD}    unsafe fun run(flag: bool): i32 {{\n        this.init()\n{run_body}        return 0\n    }}\n}}\nfun main(): i32 {{\n    unsafe {{\n        val f = F(bufEmpty::<i32>(), 0)\n        return f.run(true)\n    }}\n}}\n")
}

/// `old` is `this.buf` before the call `call`; `use_` runs after it.
pub fn field_effect(call: &str, use_: &str) -> String {
    field_program(&format!("        val old = this.buf\n        {call}\n        val k = {use_}\n"))
}

/// `a` is consumed only as an alias (a grow of the other parameter `c` may relocate it): forwarding it must not make it live.
pub fn forward_consumed_alias() -> String {
    forward_program("    unsafe fun two(a: Buf<i32>, c: Buf<i32>): i32 {\n        val g = bufGrow(&c, 4)\n        val r = this.same(a)\n        return r.cap()\n    }\n", "", "        val a = h.fresh(1)\n        val c = h.fresh(2)\n        val k = h.two(a, c)")
}
