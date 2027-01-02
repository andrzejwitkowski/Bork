//! Lowers every `programs/{build,check}` sample to MIR and verifies it (RFC 0006 M2b).
//! `MIR_VERBOSE=1` lists what is still not lowered.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use bork::frontend::{check, check_with};
use bork::mir::build::{build_program, BuildError};
use bork::mir::safepoint::{verify_executable as verify, verify_executable_with};
use bork::mono::monomorphize;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "bork") {
            out.push(path);
        }
    }
}

#[test]
fn corpus_builds_and_verifies() {
    let mut files = Vec::new();
    for suite in ["build", "check", "build_fail"] {
        collect(&root().join("programs").join(suite), &mut files);
    }
    files.sort();
    let (mut built, mut failures) = (0, Vec::new());
    let mut pending: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut unsupported: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for file in files {
        let rel = file.strip_prefix(root()).unwrap().to_string_lossy().to_string();
        let mut result = check(&fs::read_to_string(&file).unwrap());
        if !result.is_ok() {
            continue;
        }
        let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
        let Ok(mono) = monomorphize(&hir, &mut result.tcx, &report) else { continue };
        match build_program(&mono, &result.tcx) {
            Ok(bodies) => {
                let sums = bork::mir::Summaries::of(&bodies, &result.tcx);
                for body in &bodies {
                    for e in verify_executable_with(body, &result.tcx, &sums) {
                        failures.push(format!("{rel}: fn {}: {e}", body.name));
                    }
                }
                built += 1;
            }
            Err(BuildError::Unlowered { what, .. }) => pending.entry(what).or_default().push(rel),
            Err(BuildError::Unsupported(u)) => unsupported.entry(u.capability.to_string()).or_default().push(rel),
            Err(BuildError::Internal(m)) => failures.push(format!("{rel}: internal: {m}")),
        }
    }
    if std::env::var_os("MIR_VERBOSE").is_some() {
        for (what, files) in &pending {
            eprintln!("unlowered: {what} ({} programs, e.g. {})", files.len(), files[0]);
        }
        for (cap, files) in &unsupported {
            eprintln!("unsupported `{cap}`: {files:?}");
        }
        eprintln!("built {built}, pending {}", pending.values().map(Vec::len).sum::<usize>());
    }
    assert!(failures.is_empty(), "{} problems:\n{}", failures.len(), failures.join("\n"));
    assert!(pending.is_empty(), "constructs the builder does not lower: {pending:?}");
    assert!(built > 250, "corpus too thin: {built} programs built");
    // Exactly the programs the codegen gate rejects (RFC 0006 3.10), each under its named capability.
    let expected: BTreeMap<&str, Vec<&str>> = BTreeMap::from([
        ("main-signature", vec!["programs/build_fail/main_returns_i64.bork"]),
        ("object-equality", vec!["programs/build_fail/nullable_object_equality.bork", "programs/build_fail/user_eq_without_eq_method.bork"]),
        ("safe-field-enum", vec!["programs/build_fail/option/safe_field_of_enum.bork"]),
        ("unit-payload-bind", vec!["programs/build_fail/nullable_unit_equality.bork"]),
        ("unit-elem", vec!["programs/build_fail/unit_vec_element.bork"]),
        ("unit-field", vec!["programs/build_fail/unit_field.bork"]),
        ("unit-param", vec!["programs/build_fail/unit_param.bork"]),
    ]);
    let actual: BTreeMap<&str, Vec<&str>> = unsupported.iter().map(|(k, v)| (k.as_str(), v.iter().map(String::as_str).collect())).collect();
    assert_eq!(actual, expected);
}

/// A call's result sink is the assignment target's arena, not the current one (the codegen
/// `result_sink ?? sink_arena()` rule); the corpus goldens never exercise it.
#[test]
fn call_result_sink_follows_the_assignment_target() {
    let source = "class P { n: i32 }\nfun id(p: P): P { return p }\nfun main(): i32 {\n    var a = P(1)\n    a = id(P(2))\n    return a.n\n}\n";
    let text = bork::mir::emit::emit_mir(&check(source)).expect("builds");
    // Declarations print as `let _N: P [Var] a`.
    let a = text.lines().find_map(|l| l.trim().strip_prefix("let _")?.split(':').next().filter(|_| l.ends_with(" a"))).expect("local `a`");
    let call = text.lines().find(|l| l.contains("= call id(")).expect("call");
    assert!(call.contains(&format!("+current +home(_{a})")), "{text}");
}

/// A fully initialised constructor temporary is not "under construction" at a later argument's call (#390).
#[test]
fn a_finished_constructor_temporary_may_cross_a_later_argument_call() {
    let source = "class Inner { n: i32 }\nclass Outer {\n    inner: Inner\n    n: i32\n}\nfun answer(): i32 { return 42 }\nfun main(): i32 {\n    val x = Outer(Inner(7), answer())\n    return x.n\n}\n";
    emit(source).expect("builds and verifies");
}

/// Finished enum and array temporaries are complete before a later argument's call (#390).
#[test]
fn finished_enum_and_array_temporaries_may_cross_a_later_argument_call() {
    let enum_source = "enum Choice {\n    Number(n: i32)\n    Other\n}\nclass Outer {\n    c: Choice\n    n: i32\n}\nfun answer(): i32 { return 42 }\nfun main(): i32 {\n    val x = Outer(Choice.Number(7), answer())\n    return x.n\n}\n";
    emit(enum_source).expect("enum temporary builds and verifies");
    let array_source = "class Outer {\n    a: [i32; 1]\n    n: i32\n}\nfun answer(): i32 { return 42 }\nfun main(): i32 {\n    val x = Outer([7], answer())\n    return x.n\n}\n";
    emit(array_source).expect("array temporary builds and verifies");
}

/// A safe-navigation result is a finished `Option` before a later call (#390): its payload is a `.some` store.
#[test]
fn a_safe_navigation_result_may_cross_a_later_call() {
    let source = "fun answer(): i32 { return 1 }\nfun main(): i32 {\n    val name: String? = None\n    val n = name?.length\n    val k = answer()\n    return (n ?: 0) + k\n}\n";
    emit(source).expect("builds and verifies");
}

/// Valid programs that read a container element, call a function and use the element afterwards (#390): the element
/// lives in the container's arena (array literal, `assign_index`, `Vec` storage), which is protected across the call.
#[test]
fn container_elements_may_cross_a_later_call() {
    let tail = "fun f(): i32 { return 1 }\nfun main(): i32 {\n";
    let cases = [
        // Fixed array of strings, owned element.
        "    val a = [\"hello\", \"world\"]\n    val s = a[0]\n    val k = f()\n    println(s)\n    return k\n",
        // Mutable element replacement through the array, then the call.
        "    var a = [\"hello\", \"world\"]\n    a[1] = concat(\"x\", \"y\")\n    val s = a[1]\n    val k = f()\n    println(s)\n    return k\n",
        // A borrowed array.
        "    val a = [\"hello\", \"world\"]\n    val b = &a\n    val s = b[1]\n    val k = f()\n    println(s)\n    return k\n",
        // Vec element read through `get`.
        "    var v = Vec::<String>()\n    v.push(\"z\")\n    val s = v.get(0)\n    val k = f()\n    println(s)\n    return k\n",
    ];
    for body in cases {
        let source = format!("{tail}{body}}}\n");
        if let Err(e) = emit(&source) {
            panic!("{source}\n{e:?}");
        }
    }
}

/// The SP verifier lets a `String` element read from a fixed array inherit the array's protection (`contained`). That is
/// sound because `assign_index` only stores a descriptor and the ownership check refuses a value whose bytes live in a
/// shorter-lived region (or in a dynamic arena reached through an observation): the bytes outlive the array. This pins
/// that assumption from both sides (#390).
#[test]
fn a_string_element_is_only_stored_from_storage_that_outlives_the_array() {
    let head = "class Node {\n    name: String\n}\nfun f(): i32 { return 1 }\nfun main(): i32 {\n";
    let rejected = [
        // The source lives in an inner region.
        "    var a = [\"x\", \"y\"]\n    {\n        val b = [concat(\"s\", \"t\"), \"q\"]\n        a[1] = b[0]\n    }\n    val k = f()\n    println(a[1])\n    return k\n",
        // The source is read through an observation of an object in another arena.
        "    val r: ArenaRef<Node> = Node(\"live\")\n    var a = [\"x\", \"y\"]\n    if val n = r {\n        a[1] = n.name\n    }\n    val k = f()\n    println(a[1])\n    return k\n",
    ];
    for body in rejected {
        let source = format!("{head}{body}}}\n");
        let err = emit(&source).expect_err(&source);
        assert!(err[0].message.contains("inner region"), "{source}\n{err:?}");
    }
    // Sources in the same region and in a longer-lived one are fine, also across a call.
    let accepted = [
        "    val s = concat(\"p\", \"q\")\n    var a = [\"x\", \"y\"]\n    a[1] = move s\n    val k = f()\n    println(a[1])\n    return k\n",
        "    val outer = [concat(\"s\", \"t\"), \"q\"]\n    {\n        var a = [\"x\", \"y\"]\n        a[1] = outer[0]\n        val k = f()\n        println(a[1])\n    }\n    return f()\n",
        // `array_lit` copies an observed string into the array's own arena, so it stays valid across a call.
        "    val r: ArenaRef<Node> = Node(\"live\")\n    var k = 0\n    if val n = r {\n        val a = [n.name]\n        k = f()\n        println(a[0])\n    }\n    return k\n",
    ];
    for body in accepted {
        let source = format!("{head}{body}}}\n");
        if let Err(e) = emit(&source) {
            panic!("{source}\n{e:?}");
        }
    }
}

fn emit(source: &str) -> Result<String, Vec<bork::diag::Diagnostic>> {
    bork::mir::emit::emit_mir(&check(source))
}

#[test]
fn reading_a_unit_payload_binding_reports_the_capability() {
    // Only functions reachable from `main` are monomorphized, so `main` has to call `g`.
    let source = "enum S { Idle(u: unit, n: i32) }\nfun nothing() { }\nfun g(s: &S) {\n    when s {\n        Idle(u, n) => { val x = u }\n    }\n}\nfun main(): i32 {\n    val s = S.Idle(nothing(), 1)\n    g(&s)\n    return 0\n}\n";
    // Binding without reading is fine; the read is the gap.
    let err = emit(source).expect_err("reads a unit binding");
    assert!(err[0].message.contains("unit-payload-bind"), "{err:?}");
}

#[test]
fn a_negative_index_is_rejected_by_the_bounds_guard() {
    let text = emit("fun main(): i32 {\n    val a = [1, 2, 3]\n    return a[1]\n}\n").expect("builds");
    assert!(text.contains("ge(") && text.contains("lt("), "bounds guard must test both ends:\n{text}");
}

#[test]
fn signed_division_guards_min_over_minus_one_unsigned_does_not() {
    let div = |ty: &str| emit(&format!("fun f(a: {ty}, b: {ty}): {ty} {{\n    return a / b\n}}\nfun main(): i32 {{ val x: {ty} = f(1, 1)\n    return 0 }}\n")).expect("builds");
    let signed = div("i32");
    assert!(signed.contains("eq(copy _2, -1)") && signed.contains("-2147483648"), "signed division needs the MIN / -1 guard:\n{signed}");
    let unsigned = div("u32");
    assert!(!unsigned.contains("-1)"), "unsigned division only guards zero:\n{unsigned}");
}

#[test]
fn a_while_after_return_does_not_enter_its_region_on_the_return_path() {
    let text = emit("fun f(): i32 {\n    return 1\n    var i = 0\n    while (i < 2) {\n        val s = \"x\"\n        i = i + 1\n    }\n    return 2\n}\nfun main(): i32 { return f() }\n").expect("builds and verifies");
    let first_block: Vec<&str> = text.lines().skip_while(|l| !l.starts_with("fn f")).skip_while(|l| !l.contains("bb0:")).skip(1).take_while(|l| !l.contains("bb1:")).collect();
    assert!(!first_block.iter().any(|l| l.contains("region_enter r1")), "{first_block:?}");
}

/// `docs/mir/example.md` quotes the real `--emit-mir` output; fail when the printer or builder drifts.
#[test]
fn the_worked_example_doc_quotes_current_output() {
    let dir = root().join("docs/mir");
    let text = emit(&fs::read_to_string(dir.join("example.bork")).unwrap()).expect("example builds");
    let doc = fs::read_to_string(dir.join("example.md")).unwrap();
    for body in text.trim().split("\n\n") {
        assert!(doc.contains(body.trim()), "docs/mir/example.md is stale; update it from:\n{body}");
    }
}

/// A `move` that would leave an object in an arena freed before its new owner is a lifetime error `check` reports (from
/// `mir::escape`); the builder names it as a capability for any caller that skips that pass.
#[test]
fn a_move_into_a_longer_lived_owner_is_the_move_escapes_arena_capability() {
    for name in ["move_in_branch", "move_into_field", "move_not_next_statement"] {
        let source = fs::read_to_string(root().join("programs/check_fail").join(format!("{name}.bork"))).unwrap();
        let mut result = check_with(&source, false);
        let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
        let mono = bork::mono::monomorphize_unchecked(&hir, &mut result.tcx, &report).unwrap();
        let err = build_program(&mono, &result.tcx).unwrap_err();
        assert!(matches!(&err, BuildError::Unsupported(u) if u.capability.to_string() == "move-escapes-arena"), "{name}: {err:?}");
    }
}

/// A `String`/`Ref` stored through a borrowed array parameter would dangle after the call (#255).
#[test]
fn a_store_through_a_borrowed_array_is_the_borrowed_store_escapes_capability() {
    for name in ["store_string_into_borrowed_array", "store_ref_into_borrowed_array", "store_string_through_borrow_alias"] {
        let source = fs::read_to_string(root().join("programs/build_fail/borrow").join(format!("{name}.bork"))).unwrap();
        let mut result = check_with(&source, false);
        let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
        let mono = bork::mono::monomorphize_unchecked(&hir, &mut result.tcx, &report).unwrap();
        let err = build_program(&mono, &result.tcx).unwrap_err();
        assert!(matches!(&err, BuildError::Unsupported(u) if u.capability.to_string() == "borrowed-store-escapes"), "{name}: {err:?}");
    }
}

/// #500: a `var` that views an object's array (a field read or a slice, not a copy) names no owner either. The store would
/// change an edge of the object's arena under the binding's arena, which no graph hook reports.
#[test]
fn a_managed_store_through_a_view_of_a_field_array_is_rejected() {
    let build = |body: &str| {
        let source = format!("class N {{ id: i32 }}\nclass H {{ items: [ArenaRef<N>; 2] }}\nfun f(h: &H, n: ArenaRef<N>, m: ArenaRef<N>, c: bool): i32 {{\n{body}\n    return 0\n}}\nfun main(): i32 {{\n    val a: ArenaRef<N> = N(1)\n    val b: ArenaRef<N> = N(2)\n    val c: ArenaRef<N> = N(3)\n    val d: ArenaRef<N> = N(4)\n    val h = H([move a, move b])\n    return f(&h, move c, move d, false)\n}}\n");
        let mut result = check_with(&source, false);
        let (hir, report) = (result.hir.take().unwrap_or_else(|| panic!("{body}: {:?}", result.diagnostics)), result.report.take().unwrap());
        let mono = bork::mono::monomorphize_unchecked(&hir, &mut result.tcx, &report).unwrap();
        build_program(&mono, &result.tcx).map(|_| ())
    };
    for body in [
        "    var a = h.items\n    a[0] = move n",
        "    var a = h.items[0..2]\n    a[0] = move n",
        "    var a = if (c) { h.items } else { h.items }\n    a[0] = move n",
        "    var a = [move n, move m]\n    a = h.items\n    a[0] = None",
        "    var a = h.items\n    val g = { -> a[0] = None }\n    g()",
        // The view and the store in different functions: a closure and its owner, two closures, a nested closure.
        "    var a = [move n, move m]\n    val g = { -> a = h.items }\n    g()\n    a[0] = None",
        "    var a = [move n, move m]\n    a[0] = None\n    val g = { -> a = h.items }\n    g()",
        "    var a = [move n, move m]\n    val g = { -> a = h.items }\n    val k = { -> a[0] = None }\n    g()\n    k()",
        "    var a = [move n, move m]\n    val g = { ->\n        val k = { -> a = h.items }\n        k()\n    }\n    g()\n    a[0] = None",
        "    var a = h.items\n    val g = { ->\n        val k = { -> a[0] = None }\n        k()\n    }\n    g()",
        "    val g = { ->\n        var a = h.items\n        a[0] = None\n    }\n    g()",
        // The view is taken after the store in source order, but before it in the next iteration.
        "    var a = [move n, move m]\n    while (c) {\n        a[0] = None\n        a = h.items\n    }",
    ] {
        let err = build(body).expect_err(body);
        assert!(matches!(&err, BuildError::Unsupported(u) if u.capability.to_string() == "borrowed-store-escapes"), "{body}: {err:?}");
    }
    for body in ["    var a = [move n, move m]\n    a[0] = None", "    var a = [move n, move m]\n    val g = { -> a[0] = None }\n    g()", "    val v = h.items\n    var a = move v\n    a[0] = move n", "    var a = h.items\n    println(a.length)",
        // A closure that only reads the view, whatever else it writes; and a view nobody stores through.
        "    val a = h.items\n    var i = 0\n    val g = { -> i = i + a.length }\n    g()",
        "    val a = h.items\n    var i = 0\n    val g = { -> i = i + strongCount(a[0]) }\n    g()",
        "    val a = h.items\n    var i = 0\n    val g = { ->\n        val k = { -> i = i + a.length }\n        k()\n    }\n    g()",
        "    var a = [move n, move m]\n    val g = { -> a = h.items }\n    g()\n    println(a.length)",
        // Stores into an owned array from both sides.
        "    var a = [move n, move m]\n    val g = { ->\n        val k = { -> a[0] = None }\n        k()\n    }\n    g()\n    a[1] = None",
    ] {
        build(body).unwrap_or_else(|e| panic!("{body}: {e:?}"));
    }
}

#[test]
fn field_read_through_this_and_a_same_class_parameter_builds() {
    let source = "class C {\n    n: i32\n    fun twice(): i32 { return this.n + this.n }\n    fun sum(other: &C): i32 { return this.n + other.n }\n}\nfun main(): i32 {\n    val a = C(1)\n    return a.twice() + a.sum(&a)\n}\n";
    let text = emit(source).expect("this.n and other.n lower");
    assert!(!text.contains("field-access"), "{text}");
}

/// Prelude-shaped code over `Buf<T>` (#285): user source cannot write `unsafe`, so it goes through the test hook.
const BUF_SNIPPET: &str = "class H {\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }\n}\n\
class S {\n    buf: Buf<i32>\n    n: i32\n\
    unsafe fun get(i: i32): i32 {\n        val b = this.buf\n        return slotLoad(&b, i)\n    }\n\
    unsafe fun put(i: i32, v: i32) {\n        val b = this.buf\n        slotStore(&b, i, v)\n    }\n\
    unsafe fun init(cap: i32) {\n        this.buf = bufAlloc::<i32>(arenaOf(this), cap)\n    }\n\
    unsafe fun grow(c: i32) {\n        val b = this.buf\n        this.buf = bufGrow(&b, c)\n    }\n\
    unsafe fun size(): i32 {\n        return this.buf.cap()\n    }\n}\n\
fun main(): i32 {\n    unsafe {\n        val s = S(bufEmpty::<i32>(), 0)\n        s.init(2)\n        s.put(0, 40)\n        s.put(1, 2)\n        s.grow(4)\n        s.put(3, s.size())\n        return s.get(0) + s.get(1) + s.get(3) - 4\n    }\n}\n";

fn buf_fn(name: &str) -> String {
    let text = bork::mir::emit::emit_mir(&bork::frontend::check_allowing_unsafe(BUF_SNIPPET)).expect("Buf snippet builds");
    let start = text.find(&format!("fn {name}")).unwrap_or_else(|| panic!("no fn {name}:\n{text}"));
    let rest = &text[start..];
    rest[..rest[1..].find("\nfn ").map_or(rest.len(), |i| i + 1)].to_string()
}

#[test]
fn buf_slot_load_lowers_to_a_bounds_check_and_a_load() {
    let text = buf_fn("S.get");
    let [cap, ge, lt, _, load] = ["intrinsic BufCap(", "ge(", "lt(", "abort Bounds", "intrinsic SlotLoad("].map(|s| text.find(s).unwrap_or_else(|| panic!("{s}:\n{text}")));
    assert!(cap < ge && cap < lt && load > ge && load > lt, "{text}");
}

#[test]
fn buf_slot_store_is_bounds_checked() {
    let text = buf_fn("S.put");
    for s in ["intrinsic BufCap(", "ge(", "lt(", "abort Bounds", "intrinsic SlotStore("] {
        assert!(text.contains(s), "{s}:\n{text}");
    }
}

#[test]
fn buf_grow_aborts_unless_larger_and_allocates_in_the_object_arena() {
    let text = buf_fn("S.grow");
    assert!(text.contains("gt(") && text.contains("abort BufGrow"), "{text}");
    assert!(text.lines().any(|l| l.contains("intrinsic BufGrow(") && l.contains("in object_arena(")), "{text}");
}

#[test]
fn buf_alloc_arena_of_and_cap_shapes() {
    let fresh = buf_fn("S.init");
    assert!(fresh.lines().any(|l| l.contains("intrinsic ArenaOf(")), "{fresh}");
    assert!(fresh.contains("abort NegativeCapacity") && fresh.contains("intrinsic BufAlloc("), "{fresh}");
    assert!(buf_fn("S.size").contains("intrinsic BufCap("));
}

#[test]
fn a_user_class_named_buf_keeps_its_own_cap_method() {
    let src = "class Buf {\n    fun cap(): i32 { return 1 }\n}\nfun main(): i32 {\n    val b = Buf()\n    return b.cap() - 1\n}\n";
    let text = emit(src).expect("user `Buf.cap` builds as an ordinary call");
    assert!(!text.contains("BufCap"), "{text}");
}

/// `Buf<ArenaRef<C>>` in prelude-shaped code: real MIR to mutate for the T1 checks (RFC 0008 5.5, #411).
const REF_BUF_SNIPPET: &str = "class C {\n    n: i32\n}\n\
class S {\n    buf: Buf<ArenaRef<C>>\n    n: i32\n\
    unsafe fun put(i: i32, v: ArenaRef<C>) {\n        val b = this.buf\n        slotStore(&b, i, v)\n    }\n\
    unsafe fun get(i: i32): ArenaRef<C> {\n        val b = this.buf\n        return slotLoad(&b, i)\n    }\n\
    unsafe fun take(i: i32): ArenaRef<C> {\n        val b = this.buf\n        return slotTake(&b, i)\n    }\n\
    unsafe fun init(cap: i32) {\n        this.buf = bufAlloc::<ArenaRef<C>>(arenaOf(this), cap)\n    }\n\
    unsafe fun grow(c: i32) {\n        val b = this.buf\n        this.buf = bufGrow(&b, c)\n    }\n}\n\
fun main(): i32 {\n    unsafe {\n        val s = S(bufEmpty::<ArenaRef<C>>(), 0)\n        s.init(2)\n        val c: ArenaRef<C> = C(1)\n        s.put(0, c)\n        val t = s.take(0)\n        s.put(1, s.get(0))\n        s.grow(4)\n        return 0\n    }\n}\n";

fn ref_bodies() -> (Vec<bork::mir::body::Body>, bork::ty::TyCtx) {
    let mut result = bork::frontend::check_allowing_unsafe(REF_BUF_SNIPPET);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let bodies = build_program(&mono, &result.tcx).expect("Ref Buf snippet builds");
    (bodies, result.tcx)
}

/// Apply `mutate` to the first intrinsic `op` in `fn_name`, then return the verifier messages.
fn t1_after(fn_name: &str, op: bork::mir::body::IntrinsicOp, mutate: impl Fn(&mut bork::mir::body::Body, usize, usize)) -> Vec<String> {
    use bork::mir::body::StmtKind;
    let (mut bodies, tcx) = ref_bodies();
    let body = bodies.iter_mut().find(|b| b.name == fn_name).unwrap_or_else(|| panic!("no {fn_name}"));
    let at = body.blocks.iter().enumerate().find_map(|(bi, b)| b.stmts.iter().position(|s| matches!(&s.kind, StmtKind::Intrinsic { op: o, .. } if *o == op)).map(|si| (bi, si))).expect("intrinsic present");
    mutate(body, at.0, at.1);
    verify(body, &tcx).into_iter().map(|e| e.message).collect()
}

fn intrinsic_mut(b: &mut bork::mir::body::Body, bi: usize, si: usize) -> (&mut Option<bork::mir::body::Place>, &mut Vec<bork::mir::body::Operand>, &mut Option<bork::mir::body::ArenaTarget>) {
    match &mut b.blocks[bi].stmts[si].kind {
        bork::mir::body::StmtKind::Intrinsic { dst, args, arena, .. } => (dst, args, arena),
        _ => unreachable!(),
    }
}

#[test]
fn t1_unmutated_ref_buf_mir_verifies_clean() {
    let (bodies, tcx) = ref_bodies();
    for b in &bodies {
        assert!(verify(b, &tcx).is_empty(), "{}: {:?}", b.name, verify(b, &tcx));
    }
}

#[test]
fn t1_rejects_ref_slot_store_without_owner_and_grow_without_arena() {
    use bork::mir::body::IntrinsicOp::*;
    let m = t1_after("S.put", SlotStore, |b, bi, si| *intrinsic_mut(b, bi, si).2 = None);
    assert!(m.iter().any(|m| m.contains("T1: SlotStore")), "{m:?}");
    let m = t1_after("S.grow", BufGrow, |b, bi, si| *intrinsic_mut(b, bi, si).2 = None);
    assert!(m.iter().any(|m| m.contains("T1: BufGrow")), "{m:?}");
}

#[test]
fn t1_rejects_ref_load_and_take_into_projected_or_return_destinations() {
    use bork::mir::body::{IntrinsicOp::*, Place, Proj};
    for (f, op) in [("S.get", SlotLoad), ("S.take", SlotTake)] {
        let m = t1_after(f, op, |b, bi, si| {
            let (dst, _, _) = intrinsic_mut(b, bi, si);
            let local = dst.as_ref().unwrap().local;
            let mut p = Place::local(local);
            p.proj.push(Proj::Field(0));
            *dst = Some(p);
        });
        assert!(m.iter().any(|m| m.contains("T1:")), "{f} projected: {m:?}");
        let m = t1_after(f, op, |b, bi, si| {
            let ret = b.ret;
            *intrinsic_mut(b, bi, si).0 = Some(Place::local(ret));
        });
        assert!(m.iter().any(|m| m.contains("T1:")), "{f} return: {m:?}");
    }
}

#[test]
fn t1_rejects_a_buffer_operand_that_hides_the_slot_type() {
    use bork::mir::body::{Const, IntrinsicOp::*, Operand};
    let m = t1_after("S.put", SlotStore, |b, bi, si| intrinsic_mut(b, bi, si).1[0] = Operand::Const(Const::Int(0)));
    assert!(m.iter().any(|m| m.contains("T1: SlotStore")), "{m:?}");
}

/// Plain program with a `move` of a `Ref` into a field: `MoveOut` into a temporary, then `Store` with the field owner.
const MOVE_SNIPPET: &str = "class Node {\n    id: i32\n}\nclass Holder {\n    r: ArenaRef<Node>\n}\n\
fun main(): i32 {\n    val n = Node(7)\n    val a: ArenaRef<Node> = n\n    val h = Holder(None)\n    h.r = move a\n    return 0\n}\n";

/// Rewrite the destination of the first `Ref` op picked by `pick` in `func` of `source`, return verifier messages.
fn t1_ref_op(func: &str, source: &str, pick: fn(&mut bork::mir::body::RefOp) -> Option<&mut bork::mir::body::Place>, to: impl Fn(&bork::mir::body::Body, bork::mir::body::Place) -> bork::mir::body::Place) -> Vec<String> {
    let mut result = bork::frontend::check_allowing_unsafe(source);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let mut bodies = build_program(&mono, &result.tcx).unwrap();
    let body = bodies.iter_mut().find(|b| b.name == func).unwrap();
    let mut target = None;
    for (bi, blk) in body.blocks.iter_mut().enumerate() {
        for (si, s) in blk.stmts.iter_mut().enumerate() {
            if let bork::mir::body::StmtKind::Ref(op) = &mut s.kind {
                if pick(op).is_some() && target.is_none() {
                    target = Some((bi, si));
                }
            }
        }
    }
    let (bi, si) = target.expect("the program has the op");
    let old = {
        let bork::mir::body::StmtKind::Ref(op) = &mut body.blocks[bi].stmts[si].kind else { unreachable!() };
        pick(op).unwrap().clone()
    };
    let new = to(body, old);
    let bork::mir::body::StmtKind::Ref(op) = &mut body.blocks[bi].stmts[si].kind else { unreachable!() };
    *pick(op).unwrap() = new;
    verify(body, &result.tcx).into_iter().map(|e| e.message).collect()
}

fn field_of(_: &bork::mir::body::Body, mut p: bork::mir::body::Place) -> bork::mir::body::Place {
    p.proj.push(bork::mir::body::Proj::Field(0));
    p
}

fn clone_dst(op: &mut bork::mir::body::RefOp) -> Option<&mut bork::mir::body::Place> {
    if let bork::mir::body::RefOp::Clone { dst, .. } = op { Some(dst) } else { None }
}

fn move_out_dst(op: &mut bork::mir::body::RefOp) -> Option<&mut bork::mir::body::Place> {
    if let bork::mir::body::RefOp::MoveOut { dst, .. } = op { Some(dst) } else { None }
}

fn rehome_dst(op: &mut bork::mir::body::RefOp) -> Option<&mut bork::mir::body::Place> {
    if let bork::mir::body::RefOp::Rehome { dst, .. } = op { Some(dst) } else { None }
}

fn t1_hit(m: &[String], what: &str) {
    assert!(m.iter().any(|m| m.contains("T1:")), "{what}: {m:?}");
}

#[test]
fn t1_rejects_clone_into_a_projected_or_return_destination() {
    t1_hit(&t1_ref_op("main", REF_BUF_SNIPPET, clone_dst, field_of), "projected");
    t1_hit(&t1_ref_op("main", REF_BUF_SNIPPET, clone_dst, |b, _| bork::mir::body::Place::local(b.ret)), "return");
}

#[test]
fn t1_rejects_move_out_into_a_projected_destination_or_a_non_temporary() {
    t1_hit(&t1_ref_op("main", MOVE_SNIPPET, move_out_dst, field_of), "projected");
    let source_local = |b: &bork::mir::body::Body, _| bork::mir::body::Place::local(b.locals.iter().position(|l| l.kind == bork::mir::body::LocalKind::Val).map(|i| bork::mir::body::Local(i as u32)).expect("a val"));
    t1_hit(&t1_ref_op("main", MOVE_SNIPPET, move_out_dst, source_local), "val");
}

#[test]
fn t1_rejects_rehome_into_a_projected_destination() {
    t1_hit(&t1_ref_op("S.take", REF_BUF_SNIPPET, rehome_dst, field_of), "projected");
}

#[test]
fn t1_accepts_move_out_followed_by_store_and_take_followed_by_rehome() {
    let mut result = bork::frontend::check_allowing_unsafe(MOVE_SNIPPET);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let bodies = build_program(&mono, &result.tcx).unwrap();
    let text: String = bodies.iter().map(|b| bork::mir::print::print_body(b, &result.tcx)).collect();
    assert!(text.contains("ref_move_out") && text.contains("ref_store"), "{text}");
    for b in &bodies {
        assert!(verify(b, &result.tcx).is_empty(), "{}: {:?}", b.name, verify(b, &result.tcx));
    }
    // `S.take`/`S.get` (slotTake/slotLoad, then rehome into the result sink) verify clean in `t1_unmutated_ref_buf_mir_verifies_clean`.
}

const SEG_SNIPPET: &str = "class H {\n    n: i32\n    unsafe fun fresh(): SegBuf<ArenaRef<Node>> {\n        return segEmpty::<ArenaRef<Node>>()\n    }\n}\nclass Node {\n    id: i32\n}\n\
class S {\n    segs: SegBuf<ArenaRef<Node>>\n    unsafe fun grow() {\n        val old = this.segs\n        this.segs = segGrow(&old)\n    }\n}\n\
fun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val s = S(h.fresh())\n        s.grow()\n        return 0\n    }\n}\n";

#[test]
fn t1_rejects_seg_grow_without_an_arena_and_slot_ops_without_a_destination() {
    use bork::mir::body::{IntrinsicOp::*, StmtKind};
    let mut result = bork::frontend::check_allowing_unsafe(SEG_SNIPPET);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let mut bodies = build_program(&mono, &result.tcx).unwrap();
    let body = bodies.iter_mut().find(|b| b.name == "S.grow").unwrap();
    assert!(verify(body, &result.tcx).is_empty(), "{:?}", verify(body, &result.tcx));
    for blk in &mut body.blocks {
        for s in &mut blk.stmts {
            if let StmtKind::Intrinsic { op: SegGrow, arena, .. } = &mut s.kind {
                *arena = None;
            }
        }
    }
    t1_hit(&verify(body, &result.tcx).into_iter().map(|e| e.message).collect::<Vec<_>>(), "SegGrow");
    for (f, op) in [("S.get", SlotLoad), ("S.take", SlotTake)] {
        let m = t1_after(f, op, |b, bi, si| *intrinsic_mut(b, bi, si).0 = None);
        assert!(m.iter().any(|m| m.contains("has no destination")), "{f}: {m:?}");
    }
}

#[test]
fn t1_rejects_buf_grow_and_slot_store_into_an_arena_that_does_not_own_the_buffer() {
    use bork::mir::body::{ArenaTarget, IntrinsicOp::*};
    for arena in [ArenaTarget::Root, ArenaTarget::Current] {
        let m = t1_after("S.grow", BufGrow, |b, bi, si| *intrinsic_mut(b, bi, si).2 = Some(arena.clone()));
        assert!(m.iter().any(|m| m.contains("T1: BufGrow: the source buffer is not proven")), "{arena:?}: {m:?}");
        let m = t1_after("S.put", SlotStore, |b, bi, si| *intrinsic_mut(b, bi, si).2 = Some(arena.clone()));
        assert!(m.iter().any(|m| m.contains("T1: SlotStore: the buffer is not proven")), "{arena:?}: {m:?}");
    }
}

#[test]
fn t1_rejects_a_buffer_from_another_object_stored_into_this_one() {
    use bork::mir::body::{IntrinsicOp::*, Local};
    // `this.buf = bufGrow(&b, c)`: pretend the grown buffer's arena is another object's (a parameter-less method has only `this`).
    let m = t1_after("S.grow", BufGrow, |b, bi, si| *intrinsic_mut(b, bi, si).2 = Some(bork::mir::body::ArenaTarget::ObjectArena(Local(b.locals.len() as u32 - 1))));
    assert!(m.iter().any(|m| m.contains("T1:")), "{m:?}");
}

/// Chained presence binding (registered guards, a failed tail) and `r?.f` (explicit release): the observation protocol (RFC 0008 5.4, 5.6).
const OBS_SNIPPET: &str = "class Node {\n    value: i32\n}\nfun source(step: i32): ArenaRef<Node> {\n    return Node(step)\n}\n\
fun main(): i32 {\n    val r: ArenaRef<Node> = Node(1)\n    var t = 0\n    if val (a = source(1), b = source(2)) {\n        t = a.value + b.value\n    } else {\n        t = 9\n    }\n    val x = r?.value\n    return t\n}\n";

fn obs_after(mutate: impl Fn(&mut Vec<bork::mir::body::Statement>)) -> Vec<String> {
    let mut result = bork::frontend::check_allowing_unsafe(OBS_SNIPPET);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let mut bodies = build_program(&mono, &result.tcx).expect("observation snippet builds");
    let body = bodies.iter_mut().find(|b| b.name == "main").unwrap();
    for blk in &mut body.blocks {
        mutate(&mut blk.stmts);
    }
    verify(body, &result.tcx).into_iter().map(|e| e.message).collect()
}

#[test]
fn observation_protocol_verifies_clean_and_rejects_leaks_and_double_release() {
    use bork::mir::body::StmtKind;
    assert!(obs_after(|_| {}).is_empty());
    // a registered guard that is never registered holds its pin past its region
    let m = obs_after(|s| s.retain(|x| !matches!(x.kind, StmtKind::ObservationRegister { .. })));
    assert!(m.iter().any(|m| m.contains("outlives the region") || m.contains("still holds its pin")), "{m:?}");
    // `r?.f` without its release
    let m = obs_after(|s| s.retain(|x| !matches!(x.kind, StmtKind::ObservationRelease(_))));
    assert!(m.iter().any(|m| m.contains("outlives the region") || m.contains("still holds its pin")), "{m:?}");
    // a second explicit release
    let m = obs_after(|s| {
        if let Some(i) = s.iter().position(|x| matches!(x.kind, StmtKind::ObservationRelease(_))) {
            let dup = s[i].clone();
            s.insert(i + 1, dup);
        }
    });
    assert!(m.iter().any(|m| m.contains("released twice")), "{m:?}");
}

/// Every `programs/build` body that makes a `DynamicScoped` arena, with the verifier's tcx and the summaries of its program: the targets of
/// a `Ref` depend on what the callees do (#530).
fn scoped_bodies() -> Vec<(bork::mir::body::Body, std::rc::Rc<(bork::ty::TyCtx, bork::mir::Summaries)>)> {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() { walk(&p, out) } else if p.extension().is_some_and(|x| x == "bork") { out.push(p) }
        }
    }
    let mut files = Vec::new();
    walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/build"), &mut files);
    files.sort();
    let mut found = Vec::new();
    for f in files {
        let mut result = bork::frontend::check(&std::fs::read_to_string(&f).unwrap());
        // `programs/build` holds programs that build: a fixture that no longer checks or monomorphizes is a failure here,
        // not a program to skip. Only the documented "not lowered / unsupported yet" build outcomes are skipped.
        assert!(result.is_ok(), "{}: {:?}", f.display(), result.diagnostics);
        let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
        let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap_or_else(|e| panic!("{}: {e:?}", f.display()));
        let bodies = match build_program(&mono, &result.tcx) {
            Ok(b) => b,
            Err(BuildError::Unlowered { .. } | BuildError::Unsupported(_)) => continue,
            Err(BuildError::Internal(m)) => panic!("{}: internal: {m}", f.display()),
        };
        let sums = bork::mir::Summaries::of(&bodies, &result.tcx);
        let program = std::rc::Rc::new((result.tcx, sums));
        // Every fixture is scanned: a later one may hold the scoped shape an earlier one lacks.
        for b in bodies {
            if b.blocks.iter().flat_map(|x| &x.stmts).any(|s| matches!(s.kind, bork::mir::body::StmtKind::ArenaCreateDynamic { scoped: true, .. })) {
                found.push((b, program.clone()));
            }
        }
    }
    found
}

#[test]
fn conf_rejects_leases_into_a_scoped_arena_from_outside_its_scope() {
    use bork::mir::body::{ArenaTarget, StmtKind};
    let bodies = scoped_bodies();
    assert!(!bodies.is_empty(), "the corpus has a DynamicScoped arena");
    for (body, program) in bodies {
        let (tcx, sums) = &*program;
        assert!(verify_executable_with(&body, tcx, sums).is_empty(), "{}: unmodified body verifies", body.name);
        for bad in [ArenaTarget::Root] {
            let mut b = body.clone();
            for s in b.blocks.iter_mut().flat_map(|x| &mut x.stmts) {
                if let StmtKind::RegisterStrongRoot { owner, .. } = &mut s.kind {
                    *owner = bad.clone();
                }
            }
            let m: Vec<String> = verify_executable_with(&b, tcx, sums).into_iter().map(|e| e.message).collect();
            assert!(m.iter().any(|m| m.starts_with("Conf:")), "{bad:?}: {m:?}");
        }
    }
}

/// Apply `mutate` to `fn_name` of the Ref-buffer snippet and return the verifier messages. `extra` is a new `S` argument.
fn buf_mutated(fn_name: &str, mutate: impl Fn(&mut bork::mir::body::Body, bork::mir::body::Local)) -> Vec<String> {
    let (mut bodies, tcx) = ref_bodies();
    let body = bodies.iter_mut().find(|b| b.name == fn_name).unwrap();
    let this_ty = body.locals[1].ty;
    body.locals.push(bork::mir::body::LocalDecl { ty: this_ty, kind: bork::mir::body::LocalKind::Arg, name: None, region: bork::mir::body::RegionId(0) });
    let extra = bork::mir::body::Local(body.locals.len() as u32 - 1);
    mutate(body, extra);
    verify(body, &tcx).into_iter().map(|e| e.message).collect()
}

fn find_intrinsic(b: &bork::mir::body::Body, op: bork::mir::body::IntrinsicOp) -> (usize, usize) {
    use bork::mir::body::StmtKind;
    b.blocks.iter().enumerate().find_map(|(bi, blk)| blk.stmts.iter().position(|s| matches!(&s.kind, StmtKind::Intrinsic { op: o, .. } if *o == op)).map(|si| (bi, si))).expect("intrinsic present")
}

#[test]
fn buf_owner_facts_die_when_the_owner_local_is_redefined() {
    use bork::mir::body::{ArenaTarget, IntrinsicOp::BufGrow, Operand, Place, Rvalue, StmtKind};
    // `b = x.buf; x = y; BufGrow(b, ObjectArena(x))`: after the reassignment `x` names another object's arena.
    for how in ["assign", "move"] {
        let m = buf_mutated("S.grow", |b, extra| {
            let (bi, si) = find_intrinsic(b, BufGrow);
            let StmtKind::Intrinsic { arena: Some(ArenaTarget::ObjectArena(x)), .. } = &b.blocks[bi].stmts[si].kind else { panic!("object arena") };
            let x = *x;
            let kind = match how {
                "assign" => StmtKind::Assign(Place::local(x), Rvalue::Use(Operand::Copy(Place::local(extra)))),
                _ => StmtKind::Move { dst: Place::local(x), src: Place::local(extra) },
            };
            let mut s = b.blocks[bi].stmts[si].clone();
            s.kind = kind;
            b.blocks[bi].stmts.insert(si, s);
        });
        assert!(m.iter().any(|m| m.contains("T1: BufGrow: the source buffer is not proven")), "{how}: {m:?}");
    }
}

#[test]
fn buf_fields_are_written_only_with_a_buffer_the_object_owns() {
    use bork::mir::body::{IntrinsicOp::BufGrow, Operand, Place, Proj, Rvalue, StmtKind};
    // `x.buf = y.buf`: a projected source from another object.
    let m = buf_mutated("S.grow", |b, extra| {
        let this = Place::local(bork::mir::body::Local(1));
        for blk in &mut b.blocks {
            for s in &mut blk.stmts {
                if let StmtKind::Assign(dst, Rvalue::Use(src)) = &mut s.kind {
                    if *dst == (Place { local: this.local, proj: vec![Proj::Field(0)] }) {
                        *src = Operand::Copy(Place { local: extra, proj: vec![Proj::Field(0)] });
                    }
                }
            }
        }
        let _ = BufGrow;
    });
    assert!(m.iter().any(|m| m.contains("T1: a buffer is stored into")), "{m:?}");
    // A nested projection is not a field of the object.
    let m = buf_mutated("S.grow", |b, _| {
        let this = bork::mir::body::Local(1);
        for blk in &mut b.blocks {
            for s in &mut blk.stmts {
                if let StmtKind::Assign(dst, Rvalue::Use(_)) = &mut s.kind {
                    if *dst == (Place { local: this, proj: vec![Proj::Field(0)] }) {
                        dst.proj.insert(0, Proj::Field(0));
                    }
                }
            }
        }
    });
    assert!(m.iter().any(|m| m.contains("T1: a buffer is stored into")), "{m:?}");
}

/// The old fixture: a constructor that takes a buffer allocated in another object's arena.
#[test]
fn a_buffer_from_another_objects_arena_cannot_construct_this_one() {
    let src = "class C {\n    n: i32\n}\nclass H {\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<ArenaRef<C>> {\n        return bufAlloc::<ArenaRef<C>>(arenaOf(this), cap)\n    }\n}\n\
class S {\n    buf: Buf<ArenaRef<C>>\n    n: i32\n}\n\
fun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val s = S(h.fresh(2), 0)\n        return 0\n    }\n}\n";
    let mut result = bork::frontend::check_allowing_unsafe(src);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let bodies = build_program(&mono, &result.tcx).expect("builds");
    let main = bodies.iter().find(|b| b.name == "main").unwrap();
    let m: Vec<String> = verify(main, &result.tcx).into_iter().map(|e| e.message).collect();
    assert!(m.iter().any(|m| m.contains("T1: a buffer is stored into")), "{m:?}");
}

#[test]
fn a_relocated_buffer_and_its_copies_are_dead_after_a_grow() {
    use bork::mir::body::{IntrinsicOp::*, Operand, StmtKind};
    let m = buf_mutated("S.grow", |b, _| {
        let (bi, si) = find_intrinsic(b, BufGrow);
        let StmtKind::Intrinsic { args, .. } = &b.blocks[bi].stmts[si].kind else { unreachable!() };
        let old = args[0].clone();
        let mut s = b.blocks[bi].stmts[si].clone();
        s.kind = StmtKind::Intrinsic { dst: None, op: BufCap, args: vec![Operand::Reborrow(old.place().unwrap().clone())], arena: None };
        b.blocks[bi].stmts.insert(si + 1, s);
    });
    assert!(m.iter().any(|m| m.contains("relocated by a grow")), "{m:?}");
}

#[test]
fn a_value_holding_a_raw_buf_is_not_copied_across_arenas() {
    use bork::mir::body::{ArenaTarget, Place, StmtKind};
    let m = buf_mutated("S.put", |b, extra| {
        let mut s = b.blocks[0].stmts[0].clone();
        s.kind = StmtKind::CopyInto { dst: Place::local(extra), src: Place::local(bork::mir::body::Local(1)), arena: ArenaTarget::Root };
        b.blocks[0].stmts.insert(0, s);
    });
    assert!(m.iter().any(|m| m.contains("copied across arenas")), "{m:?}");
}

#[test]
fn conf_follows_a_lease_made_through_an_object_arena() {
    use bork::mir::body::{ArenaTarget, RefOp, StmtKind};
    // The corpus makes `ref_create source=current target=object_arena(_n)` into a scoped arena; from `root` it must fail.
    // A body whose `Create` targets an unscoped object arena says nothing: every body is tried, and the rule must fire in at
    // least one (one with a `Create` into a scoped arena), not in the first body that has any `Create`.
    let (mut mutated, mut fired) = (0, 0);
    for (body, program) in scoped_bodies() {
        let (tcx, sums) = &*program;
        let mut b = body.clone();
        let mut hit = false;
        for s in b.blocks.iter_mut().flat_map(|x| &mut x.stmts) {
            if let StmtKind::Ref(RefOp::Create { source, target: ArenaTarget::ObjectArena(_), .. }) = &mut s.kind {
                *source = ArenaTarget::Root;
                hit = true;
            }
        }
        if hit {
            mutated += 1;
            let m: Vec<String> = verify_executable_with(&b, tcx, sums).into_iter().map(|e| e.message).collect();
            fired += m.iter().any(|m| m.starts_with("Conf: Create")) as usize;
        }
    }
    assert!(mutated > 0, "no `ref_create ... object_arena` in a scoped-arena body of the corpus");
    assert!(fired > 0, "the rule never fired in {mutated} mutated bodies");
}

/// In `S.grow`: the local that holds `this.buf` before the grow, and the grow's position.
fn grow_site(b: &bork::mir::body::Body) -> (bork::mir::body::Local, bork::mir::body::Place, usize, usize) {
    use bork::mir::body::{IntrinsicOp::BufGrow, Operand, Rvalue, StmtKind};
    let (bi, si) = find_intrinsic(b, BufGrow);
    let StmtKind::Intrinsic { args, .. } = &b.blocks[bi].stmts[si].kind else { unreachable!() };
    let buf = args[0].place().unwrap().local;
    let load = b.blocks.iter().flat_map(|blk| &blk.stmts).find_map(|s| match &s.kind {
        StmtKind::Assign(d, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) if d.local == buf && d.is_bare() => Some(src.clone()),
        _ => None,
    });
    (buf, load.expect("`val b = this.buf`"), bi, si)
}

fn push_right_after_grow(b: &mut bork::mir::body::Body, extra: Vec<bork::mir::body::StmtKind>) {
    let (_, _, bi, si) = grow_site(b);
    let template = b.blocks[bi].stmts[si].clone();
    for (i, kind) in extra.into_iter().enumerate() {
        let mut s = template.clone();
        s.kind = kind;
        b.blocks[bi].stmts.insert(si + 1 + i, s);
    }
}

fn push_after_grow(b: &mut bork::mir::body::Body, extra: Vec<bork::mir::body::StmtKind>) {
    let (_, _, bi, si) = grow_site(b);
    let template = b.blocks[bi].stmts[si].clone();
    let end = b.blocks[bi].stmts.len();
    for (i, kind) in extra.into_iter().enumerate() {
        let mut s = template.clone();
        s.kind = kind;
        b.blocks[bi].stmts.insert(end + i, s);
    }
}

fn buf_local(b: &mut bork::mir::body::Body) -> bork::mir::body::Local {
    let (buf, ..) = grow_site(b);
    let decl = b.locals[buf.0 as usize].clone();
    b.locals.push(decl);
    bork::mir::body::Local(b.locals.len() as u32 - 1)
}

#[test]
fn a_second_load_of_the_same_buffer_field_is_the_same_storage() {
    use bork::mir::body::{IntrinsicOp::*, Operand, Place, Rvalue, StmtKind};
    let m = buf_mutated("S.grow", |b, _| {
        let (_, load, bi, si) = grow_site(b);
        let extra = buf_local(b);
        let mut s = b.blocks[bi].stmts[si].clone();
        s.kind = StmtKind::Assign(Place::local(extra), Rvalue::Use(Operand::Copy(load)));
        b.blocks[bi].stmts.insert(si, s);
        push_after_grow(b, vec![StmtKind::Intrinsic { dst: None, op: BufCap, args: vec![Operand::Reborrow(Place::local(extra))], arena: None }]);
    });
    assert!(m.iter().any(|m| m.contains("relocated by a grow")), "an independent load of the old storage after the grow: {m:?}");
}

#[test]
fn a_copy_of_a_relocated_buffer_stays_relocated() {
    use bork::mir::body::{IntrinsicOp::*, Operand, Place, Rvalue, StmtKind};
    let m = buf_mutated("S.grow", |b, _| {
        let (old, ..) = grow_site(b);
        let copy = buf_local(b);
        push_after_grow(b, vec![
            StmtKind::Assign(Place::local(copy), Rvalue::Use(Operand::Copy(Place::local(old)))),
            StmtKind::Intrinsic { dst: None, op: BufCap, args: vec![Operand::Reborrow(Place::local(copy))], arena: None },
        ]);
    });
    let n = m.iter().filter(|m| m.contains("relocated by a grow")).count();
    assert!(n >= 2, "the copy itself, then its use: {m:?}");
}

#[test]
fn a_new_buffer_field_store_revives_the_field_but_not_the_old_alias() {
    use bork::mir::body::{IntrinsicOp::*, Operand, Place, Proj, Rvalue, StmtKind};
    // `S.grow` stores the grown buffer back, so a fresh load of the field is fine; the old local is not.
    let ok = buf_mutated("S.grow", |b, _| {
        let (_, load, ..) = grow_site(b);
        let fresh = buf_local(b);
        push_after_grow(b, vec![
            StmtKind::Assign(Place::local(fresh), Rvalue::Use(Operand::Copy(load))),
            StmtKind::Intrinsic { dst: None, op: BufCap, args: vec![Operand::Reborrow(Place::local(fresh))], arena: None },
        ]);
        let _ = Proj::Deref;
    });
    assert!(!ok.iter().any(|m| m.contains("relocated by a grow")), "{ok:?}");
    // The field is live again, the old name for the old storage is not: reviving the field must not revive aliases.
    let stale = buf_mutated("S.grow", |b, _| {
        let (old, ..) = grow_site(b);
        push_after_grow(b, vec![StmtKind::Intrinsic { dst: None, op: BufCap, args: vec![Operand::Reborrow(Place::local(old))], arena: None }]);
    });
    assert!(stale.iter().any(|m| m.contains("relocated by a grow")), "{stale:?}");
}

#[test]
fn a_load_through_another_local_of_a_relocated_field_is_dead_too() {
    use bork::mir::body::{IntrinsicOp::*, Operand, Place, Proj, Rvalue, StmtKind};
    // Two locals can name one object: `y.buf` after `x.buf` was grown is the same relocated storage.
    let m = buf_mutated("S.grow", |b, y| {
        let extra = buf_local(b);
        push_right_after_grow(b, vec![
            StmtKind::Assign(Place::local(extra), Rvalue::Use(Operand::Copy(Place { local: y, proj: vec![Proj::Field(0)] }))),
            StmtKind::Intrinsic { dst: None, op: BufCap, args: vec![Operand::Reborrow(Place::local(extra))], arena: None },
        ]);
    });
    assert!(m.iter().any(|m| m.contains("relocated by a grow")), "{m:?}");
}

#[test]
fn a_redefined_base_local_does_not_make_the_old_storage_live_again() {
    use bork::mir::body::{IntrinsicOp::*, Operand, Place, Proj, Rvalue, StmtKind};
    let m = buf_mutated("S.grow", |b, y| {
        let extra = buf_local(b);
        let this = bork::mir::body::Local(1);
        push_right_after_grow(b, vec![
            // `this = y` rebinds the local, the grown object is still reachable through another name.
            StmtKind::Assign(Place::local(this), Rvalue::Use(Operand::Copy(Place::local(y)))),
            StmtKind::Assign(Place::local(extra), Rvalue::Use(Operand::Copy(Place { local: this, proj: vec![Proj::Field(0)] }))),
            StmtKind::Intrinsic { dst: None, op: BufCap, args: vec![Operand::Reborrow(Place::local(extra))], arena: None },
        ]);
    });
    assert!(m.iter().any(|m| m.contains("relocated by a grow")), "{m:?}");
}

#[test]
fn a_view_of_a_relocated_buffer_is_rejected() {
    use bork::mir::body::{IntrinsicOp::*, Operand, Place, StmtKind};
    let m = buf_mutated("S.grow", |b, _| {
        let (old, ..) = grow_site(b);
        push_after_grow(b, vec![StmtKind::Intrinsic { dst: None, op: SlotView, args: vec![Operand::Reborrow(Place::local(bork::mir::body::Local(1))), Operand::Reborrow(Place::local(old)), Operand::Const(bork::mir::body::Const::Int(0))], arena: None }]);
    });
    assert!(m.iter().any(|m| m.contains("relocated by a grow")), "{m:?}");
}

#[test]
fn none_into_a_ref_field_initialises_an_empty_slot_but_never_overwrites_a_lease() {
    use bork::mir::body::{Const, Operand, RefOp, Rvalue, StmtKind};
    let build = || {
        let mut result = bork::frontend::check_allowing_unsafe(MOVE_SNIPPET);
        let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
        let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
        let bodies = build_program(&mono, &result.tcx).unwrap();
        (bodies.into_iter().find(|b| b.name == "main").unwrap(), result.tcx)
    };
    let replace = |nth: usize| {
        let (mut main, tcx) = build();
        assert!(verify(&main, &tcx).is_empty());
        let mut seen = 0;
        'find: for blk in main.blocks.iter_mut() {
            for i in 0..blk.stmts.len() {
                if let StmtKind::Ref(RefOp::Store { slot, .. }) = &blk.stmts[i].kind {
                    if seen == nth {
                        let mut extra = blk.stmts[i].clone();
                        extra.kind = StmtKind::Assign(slot.clone(), Rvalue::Use(Operand::Const(Const::None)));
                        blk.stmts.insert(i, extra);
                        break 'find;
                    }
                    seen += 1;
                }
            }
        }
        verify(&main, &tcx).into_iter().map(|e| e.message).collect::<Vec<_>>()
    };
    // A `None` written into the slot just before the constructor's `ref_store_fresh _7.0 none` initialises an empty slot:
    // the complete verifier accepts it (any other error would stop the lease analysis and hide the rule under test).
    let init = replace(0);
    assert!(init.is_empty(), "{init:?}");
    // The later `h.r = move a` replaces a lease that exists: a bare `None` would leak it.
    let leak = replace(1);
    assert!(leak.iter().any(|m| m.contains("written without `Store`")), "{leak:?}");
}


#[test]
fn a_projected_buffer_that_is_grown_is_relocated_with_its_aliases() {
    use bork::mir::body::{IntrinsicOp::*, Operand, Place, Proj, StmtKind};
    let field = |depth: usize| Place { local: bork::mir::body::Local(1), proj: vec![Proj::Field(0); depth] };
    let grown_through = |depth: usize| {
        buf_mutated("S.grow", |b, _| {
            let (bi, si) = find_intrinsic(b, BufGrow);
            let mut after = b.blocks[bi].stmts[si].clone();
            after.kind = StmtKind::Intrinsic { dst: None, op: BufCap, args: vec![Operand::Reborrow(field(1))], arena: None };
            let StmtKind::Intrinsic { args, .. } = &mut b.blocks[bi].stmts[si].kind else { unreachable!() };
            args[0] = Operand::Reborrow(field(depth));
            b.blocks[bi].stmts.insert(si + 1, after);
        })
    };
    // `this.buf` grown directly: the old storage is dead until the field is stored, and the local that loaded it too.
    let m = grown_through(1);
    assert!(m.iter().any(|m| m.contains("relocated by a grow")), "{m:?}");
    // A projection that is not one field cannot be tracked and is rejected.
    let m = grown_through(2);
    assert!(m.iter().any(|m| m.contains("not one field")), "{m:?}");
}

fn move_main_after(mutate: impl Fn(&mut bork::mir::body::Body)) -> Vec<String> {
    let mut result = bork::frontend::check_allowing_unsafe(MOVE_SNIPPET);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let mut main = build_program(&mono, &result.tcx).unwrap().into_iter().find(|b| b.name == "main").unwrap();
    assert!(verify(&main, &result.tcx).is_empty());
    mutate(&mut main);
    verify(&main, &result.tcx).into_iter().map(|e| e.message).collect()
}

fn fresh_store_at(b: &bork::mir::body::Body, fresh: bool) -> (usize, usize) {
    use bork::mir::body::{RefOp, StmtKind};
    b.blocks.iter().enumerate().find_map(|(bi, blk)| blk.stmts.iter().position(|s| matches!(&s.kind, StmtKind::Ref(RefOp::Store { fresh: f, .. }) if *f == fresh)).map(|si| (bi, si))).expect("store")
}

#[test]
fn a_fresh_store_must_hit_an_empty_slot_of_an_unaliased_new_object() {
    use bork::mir::body::{Operand, Place, RefOp, Rvalue, StmtKind};
    // Initialisation of the constructor's slot passes (`move_main_after` checks the unmutated body first).
    let dup = move_main_after(|b| {
        let (bi, si) = fresh_store_at(b, true);
        let again = b.blocks[bi].stmts[si].clone();
        b.blocks[bi].stmts.insert(si + 1, again);
    });
    assert!(dup.iter().any(|m| m.contains("fresh Store") && m.contains("empty slot")), "repeated initialisation: {dup:?}");
    // A store the builder emitted as non-fresh, forced fresh: the slot already holds the moved lease.
    let forced = move_main_after(|b| {
        let (bi, si) = fresh_store_at(b, false);
        if let StmtKind::Ref(RefOp::Store { fresh, .. }) = &mut b.blocks[bi].stmts[si].kind {
            *fresh = true;
        }
    });
    assert!(forced.iter().any(|m| m.contains("fresh Store")), "{forced:?}");
    // An alias of the new object: a write through it makes the `fresh` store through the original unprovable.
    let aliased = move_main_after(|b| {
        let (bi, si) = fresh_store_at(b, true);
        let StmtKind::Ref(RefOp::Store { slot, .. }) = &b.blocks[bi].stmts[si].kind else { unreachable!() };
        let obj = slot.local;
        let decl = b.locals[obj.0 as usize].clone();
        b.locals.push(decl);
        let alias = bork::mir::body::Local(b.locals.len() as u32 - 1);
        let mut copy = b.blocks[bi].stmts[si].clone();
        copy.kind = StmtKind::Assign(Place::local(alias), Rvalue::Use(Operand::Copy(Place::local(obj))));
        b.blocks[bi].stmts.insert(si, copy);
    });
    assert!(aliased.iter().any(|m| m.contains("fresh Store")), "{aliased:?}");
}

#[test]
fn a_value_holding_a_buf_through_an_enum_or_a_nullable_is_not_copied_across_arenas() {
    use bork::mir::body::{ArenaTarget, Place, StmtKind};
    let src = "class S {\n    buf: Buf<i32>\n    n: i32\n}\nenum W {\n    Has(s: S)\n    No\n}\nfun main(): i32 {\n    unsafe {\n        val s = S(bufEmpty::<i32>(), 0)\n        val w = W.Has(s)\n        val o: S? = Some(s)\n        return 0\n    }\n}\n";
    let mut result = bork::frontend::check_allowing_unsafe(src);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let main = build_program(&mono, &result.tcx).unwrap().into_iter().find(|b| b.name == "main").unwrap();
    for name in ["W", "S?"] {
        let local = main.locals.iter().position(|l| result.tcx.display(l.ty).to_string() == name).unwrap_or_else(|| panic!("a local of type {name}"));
        let mut b = main.clone();
        let ret = b.blocks.iter().position(|blk| matches!(blk.term.as_ref().map(|t| &t.kind), Some(bork::mir::body::TermKind::Return))).expect("a return block");
        let mut s = b.blocks[ret].stmts.last().cloned().unwrap_or_else(|| b.blocks[0].stmts[0].clone());
        let l = bork::mir::body::Local(local as u32);
        s.kind = StmtKind::CopyInto { dst: Place::local(l), src: Place::local(l), arena: ArenaTarget::Root };
        b.blocks[ret].stmts.push(s);
        let m: Vec<String> = verify(&b, &result.tcx).into_iter().map(|e| e.message).collect();
        assert!(m.iter().any(|m| m.contains("copied across arenas")), "{name}: {m:?}");
    }
}

// --- #414 review: a buffer is published into one field only; a call hands out a fresh object ---

/// Verifier messages of `S.t` in a snippet of a two-`Buf`-field object (the prelude shape, written by hand). `mutate`
/// edits the built MIR: the language's ownership rules forbid some of these stores in source, MIR lowering must not allow them.
fn publish_msgs(body: &str, mutate: impl Fn(&mut bork::mir::body::Body)) -> Vec<String> {
    let src = format!("class S {{\n    a: Buf<i32>\n    b: Buf<i32>\n    unsafe fun t(c: i32): i32 {{\n{body}\n        return 0\n    }}\n}}\n\
fun main(): i32 {{\n    unsafe {{\n        val s = S(bufEmpty::<i32>(), bufEmpty::<i32>())\n        return s.t(4)\n    }}\n}}\n");
    let mut result = bork::frontend::check_allowing_unsafe(&src);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let mut bodies = build_program(&mono, &result.tcx).expect("builds");
    let b = bodies.iter_mut().find(|b| b.name == "S.t").expect("S.t");
    mutate(b);
    verify(b, &result.tcx).into_iter().map(|e| e.message).collect()
}

/// Every `field = move local` store, as (statement, destination, source), whichever way the builder spells the move.
fn field_moves(b: &mut bork::mir::body::Body) -> Vec<&mut bork::mir::body::Statement> {
    use bork::mir::body::{Operand, Rvalue, StmtKind};
    b.blocks
        .iter_mut()
        .flat_map(|blk| blk.stmts.iter_mut())
        .filter(|s| match &s.kind {
            StmtKind::Move { dst, src } => !dst.is_bare() && src.is_bare(),
            StmtKind::Assign(dst, Rvalue::Use(Operand::Move(src))) => !dst.is_bare() && src.is_bare(),
            _ => false,
        })
        .collect()
}

/// Turn every `field = move local` into a copy; with `same`, make each of them store the first one's local: one
/// allocation published into several fields, still nameable through its local.
fn keep_locals(b: &mut bork::mir::body::Body, same: bool) {
    use bork::mir::body::{Operand, Rvalue, StmtKind};
    let mut first = None;
    for s in field_moves(b) {
        let (dst, src) = match &s.kind {
            StmtKind::Move { dst, src } => (dst.clone(), src.clone()),
            StmtKind::Assign(dst, Rvalue::Use(Operand::Move(src))) => (dst.clone(), src.clone()),
            _ => unreachable!(),
        };
        let src = if same { first.get_or_insert(src).clone() } else { src };
        s.kind = StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src)));
    }
}

fn publish_one_local(b: &mut bork::mir::body::Body) {
    keep_locals(b, true);
}

const NO_ALIAS: &str = "no other field holds";
const ALLOC: &str = "        val x = bufAlloc::<i32>(arenaOf(this), 2)\n";
const ALLOC2: &str = "        val z = bufAlloc::<i32>(arenaOf(this), 2)\n";

#[test]
fn one_allocation_is_published_into_one_field_only() {
    // Control: a new allocation per field is fine.
    let ok = publish_msgs(&format!("{ALLOC}{ALLOC2}        this.a = move x\n        this.b = move z"), |_| {});
    assert!(ok.is_empty(), "{ok:?}");
    // The same allocation into two fields (different field indices).
    let m = publish_msgs(&format!("{ALLOC}{ALLOC2}        this.a = move x\n        this.b = move z"), publish_one_local);
    assert!(m.iter().any(|m| m.contains(NO_ALIAS)), "{m:?}");
    // A buffer loaded from one field and written into another.
    let m = publish_msgs("        val x = this.a\n        this.b = move x", |_| {});
    assert!(m.iter().any(|m| m.contains(NO_ALIAS)), "{m:?}");
    // The same field: the field is given storage it already holds.
    let m = publish_msgs("        val x = this.a\n        this.a = move x", |_| {});
    assert!(m.iter().any(|m| m.contains(NO_ALIAS)), "{m:?}");
}

#[test]
fn a_same_arena_field_copy_between_objects_is_not_a_publication_proof() {
    // `y = this` makes the arena of `y` provably the same, which `field_store` accepts; the storage is still shared.
    let m = publish_msgs("        val y = this\n        this.a = y.a", |_| {});
    assert!(m.iter().any(|m| m.contains(NO_ALIAS)), "{m:?}");
}

#[test]
fn an_in_place_grow_relocates_every_name_of_the_published_storage() {
    // `x` is published into `this.a` (kept as a copy), then `this.a` is grown in place: `x` names the old storage.
    let grow = "        val o = this.a\n        this.a = bufGrow(&o, c)\n";
    let keep = |b: &mut bork::mir::body::Body| keep_locals(b, false);
    let m = publish_msgs(&format!("{ALLOC}        this.a = move x\n{grow}        return slotLoad(&o, 0) + slotLoad(&o, 1)"), keep);
    // `o` loaded the field before the grow, so it is dead afterwards (control for the alias below).
    assert!(m.iter().any(|m| m.contains("relocated by a grow")), "{m:?}");
    // The allocation's own local, used after the in-place grow, is the alias the field-keyed relocation must reach.
    let src = format!("{ALLOC}        this.a = move x\n{grow}");
    let alias_use = |b: &mut bork::mir::body::Body| {
        use bork::mir::body::{IntrinsicOp::BufCap, Operand, Place, StmtKind};
        keep(b);
        let (bi, si) = find_intrinsic(b, bork::mir::body::IntrinsicOp::BufGrow);
        let x = b.blocks.iter().flat_map(|blk| &blk.stmts).find_map(|s| match &s.kind {
            StmtKind::Assign(d, bork::mir::body::Rvalue::Use(Operand::Copy(src))) if !d.is_bare() && src.is_bare() => Some(src.local),
            _ => None,
        }).expect("the published local");
        let mut s = b.blocks[bi].stmts[si].clone();
        s.kind = StmtKind::Intrinsic { dst: None, op: BufCap, args: vec![Operand::Reborrow(Place::local(x))], arena: None };
        let end = b.blocks[bi].stmts.len();
        b.blocks[bi].stmts.insert(end, s);
    };
    let m = publish_msgs(&src, alias_use);
    assert!(m.iter().any(|m| m.contains("relocated by a grow")), "{m:?}");
    // Control: no use of the alias, nothing reported.
    let ok = publish_msgs(&src, keep);
    assert!(ok.is_empty(), "{ok:?}");
}

#[test]
fn a_fresh_object_handed_to_a_call_is_no_longer_provably_fresh() {
    use bork::mir::body::{BlockId, Block, Operand, Place, RefOp, StmtKind, TermKind};
    let m = move_main_after(|b| {
        let (bi, si) = fresh_store_at(b, true);
        let StmtKind::Ref(RefOp::Store { slot, .. }) = &b.blocks[bi].stmts[si].kind else { unreachable!() };
        let obj = slot.local;
        // Cut the block before the fresh store: `call g(obj)` ends the first half, the store starts the second.
        let template = b.blocks[bi].term.clone().expect("terminator");
        let rest = b.blocks[bi].stmts.split_off(si);
        let tail = Block { stmts: rest, term: b.blocks[bi].term.take() };
        b.blocks.push(tail);
        let next = BlockId(b.blocks.len() as u32 - 1);
        let mut call = template;
        call.kind = TermKind::Call { callee: "g".into(), args: vec![Operand::Copy(Place::local(obj))], hidden: vec![], dest: Place::local(b.ret), target: Some(next), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
        b.blocks[bi].term = Some(call);
    });
    assert!(m.iter().any(|m| m.contains("fresh Store") && m.contains("empty slot")), "{m:?}");
}

#[test]
fn a_copy_made_before_publication_is_relocated_with_the_field() {
    // x = alloc; y = x; this.a = x; grow(this.a); use(y): `y` named the storage before it became `this.a`'s.
    let body = format!("{ALLOC}        val y = x\n        this.a = move x\n        val o = this.a\n        this.a = bufGrow(&o, c)\n        return slotLoad(&y, 0)");
    let m = publish_msgs(&body, |_| {});
    assert!(m.iter().any(|m| m.contains("relocated by a grow")), "{m:?}");
    // Control: the same without the use of the old name.
    let ok = publish_msgs(&format!("{ALLOC}        val y = x\n        this.a = move x\n        val o = this.a\n        this.a = bufGrow(&o, c)"), |_| {});
    assert!(ok.is_empty(), "{ok:?}");
}

#[test]
fn a_ref_payload_slot_of_an_enum_variant_is_written_only_by_store() {
    use bork::mir::body::{Proj, RefOp, Rvalue, StmtKind};
    let src = "class Node {\n    id: i32\n}\nenum Slot {\n    Empty,\n    Held(node: ArenaRef<Node>, tag: i32),\n}\n\
fun main(): i32 {\n    val n = Node(7)\n    val a: ArenaRef<Node> = n\n    val s = Slot.Held(a, 4)\n    return 0\n}\n";
    let mut result = bork::frontend::check_allowing_unsafe(src);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let mut main = build_program(&mono, &result.tcx).unwrap().into_iter().find(|b| b.name == "main").unwrap();
    assert!(verify(&main, &result.tcx).is_empty());
    // The builder's `Store` into `s@1.0` becomes a plain copy: it would drop the slot's lease without a release.
    let mut done = false;
    for s in main.blocks.iter_mut().flat_map(|b| &mut b.stmts) {
        if let StmtKind::Ref(RefOp::Store { slot, value, .. }) = &s.kind {
            if slot.proj.iter().any(|p| matches!(p, Proj::Variant(_))) && !done {
                s.kind = StmtKind::Assign(slot.clone(), Rvalue::Use(value.clone()));
                done = true;
            }
        }
    }
    assert!(done, "a variant payload Store");
    let m: Vec<String> = verify(&main, &result.tcx).into_iter().map(|e| e.message).collect();
    // Excluded by the structural verifier (`verify.rs`) even before the lease analysis: the existing invariant is that a
    // `Ref` payload slot is written by `Store` only. The lease check (`place_ty` now types variant payloads) agrees.
    assert!(m.iter().any(|m| m.contains("without `Store`")), "{m:?}");
}

// --- #414 final cleanup ---

#[test]
fn bufalloc_takes_its_owner_from_a_separately_bound_arenaof() {
    // OCR claimed `buf_owner` reads the arena operand as a buffer and is always `None`. `ArenaOf` records the owner of the
    // local it defines, so `val a = arenaOf(this); bufAlloc(a, ..)` is proven exactly like the inline form.
    let split = publish_msgs("        val a = arenaOf(this)\n        val x = bufAlloc::<i32>(a, 2)\n        this.a = move x", |_| {});
    assert!(split.is_empty(), "{split:?}");
}

#[test]
fn a_copy_published_on_one_path_only_is_relocated_after_the_join() {
    // `y` is a copy of the allocation; only one path publishes it as `this.a`. After the join `y` has no single identity,
    // but it may name the field's storage, so growing that field must still consume it.
    let body = "        val x = bufAlloc::<i32>(arenaOf(this), 2)\n        val y = x\n        if (c > 0) {\n            this.a = move x\n        }\n        val o = this.a\n        this.a = bufGrow(&o, c)\n        return slotLoad(&y, 0)";
    let m = publish_msgs(body, |_| {});
    assert!(m.iter().any(|m| m.contains("relocated by a grow")), "{m:?}");
}

/// Every (body, tcx, call block, local, field) of the corpus where the body has a scoped arena and a call, and the local is of
/// a class with a `Ref` field.
fn scoped_calls_with_ref_fields() -> Vec<(bork::mir::body::Body, std::rc::Rc<(bork::ty::TyCtx, bork::mir::Summaries)>, usize, bork::mir::body::Local, u32)> {
    use bork::mir::body::TermKind;
    let mut out = Vec::new();
    for (body, program) in scoped_bodies() {
        let tcx = &program.0;
        for (bi, blk) in body.blocks.iter().enumerate() {
            if !matches!(blk.term.as_ref().map(|t| &t.kind), Some(TermKind::Call { .. })) {
                continue;
            }
            for (i, l) in body.locals.iter().enumerate() {
                let Some(fields) = tcx.record_name(tcx.deref_ty(l.ty)).and_then(|n| body.classes.get(n)) else { continue };
                if let Some(f) = fields.iter().position(|t| tcx.is_arena_ref(*t)) {
                    out.push((body.clone(), program.clone(), bi, bork::mir::body::Local(i as u32), f as u32));
                }
            }
        }
    }
    out
}

#[test]
fn a_projected_ref_field_is_possibly_scoped_when_passed_to_a_call() {
    use bork::mir::body::{Local, LocalDecl, LocalKind, Operand, Place, Proj, RefOp, Statement, StmtKind, TermKind};
    let (mut rejected, mut blocked_by_structure) = (0, 0);
    let candidates = scoped_calls_with_ref_fields();
    assert!(!candidates.is_empty(), "no corpus body with a scoped arena, a call and a local of a class with a `Ref` field");
    for (mut b, program, bi, obj, field) in candidates {
        // As the builder passes a field: a clone in a temporary, which the call takes over (#541). The clone keeps the target of the field.
        let from = Place { local: obj, proj: vec![Proj::Field(field)] };
        let class = program.0.record_name(program.0.deref_ty(b.locals[obj.0 as usize].ty)).unwrap();
        let temp = Place::local(Local(b.locals.len() as u32));
        b.locals.push(LocalDecl { ty: b.classes[class][field as usize], kind: LocalKind::Temp, name: None, region: b.blocks[bi].term.as_ref().unwrap().region });
        if let Some(TermKind::Call { args, .. }) = b.blocks[bi].term.as_mut().map(|t| &mut t.kind) {
            args.push(Operand::Move(temp.clone()));
        }
        let clone = Statement { kind: StmtKind::Ref(RefOp::Clone { dst: temp, src: Operand::Copy(from) }), region: b.blocks[bi].term.as_ref().unwrap().region, ..b.blocks[0].stmts[0].clone() };
        b.blocks[bi].stmts.push(clone);
        let m: Vec<String> = verify(&b, &program.0).into_iter().map(|e| e.message).collect();
        if m.iter().any(|m| m.starts_with("Conf:") && m.contains("passed to a call")) {
            rejected += 1;
        } else if m.is_empty() {
            // #482 (B): `frefs` allows a projected `Ref` field only when every stored target is `None` or unscoped (`Program`).
            // Trace each `RefOp::Store` into `field` back through local copies/moves to its `ArenaCreateDynamic` and confirm `scoped=false`.
            assert_eq!(b.name, "main", "unexpected allowed projected Ref field in `{}` obj={obj:?} field={field}", b.name);
            assert_eq!(field, 1, "unexpected allowed projected Ref field index {field} in `{}`", b.name);
            let mut scoped_arenas = std::collections::HashSet::new();
            let mut obj_arena = std::collections::HashMap::new();
            let mut ref_target_arena = std::collections::HashMap::new();
            for s in b.blocks.iter().flat_map(|bl| &bl.stmts) {
                match &s.kind {
                    bork::mir::body::StmtKind::ArenaCreateDynamic { dst, scoped: true, .. } => {
                        scoped_arenas.insert(dst.0);
                    }
                    bork::mir::body::StmtKind::Alloc { dst, arena, .. } if dst.is_bare() => {
                        obj_arena.insert(dst.local, arena.clone());
                    }
                    bork::mir::body::StmtKind::Assign(dst, bork::mir::body::Rvalue::Use(Operand::Copy(src) | Operand::Move(src)))
                        if dst.is_bare() && src.is_bare() =>
                    {
                        if let Some(a) = obj_arena.get(&src.local).cloned() {
                            obj_arena.insert(dst.local, a);
                        }
                        if let Some(a) = ref_target_arena.get(&src.local).cloned() {
                            ref_target_arena.insert(dst.local, a);
                        }
                    }
                    bork::mir::body::StmtKind::Ref(bork::mir::body::RefOp::Create { dst, target, .. }) if dst.is_bare() => {
                        let a = match target {
                            bork::mir::body::ArenaTarget::ObjectArena(l) | bork::mir::body::ArenaTarget::Home(l) => {
                                obj_arena.get(l).cloned().unwrap_or_else(|| target.clone())
                            }
                            other => other.clone(),
                        };
                        ref_target_arena.insert(dst.local, a);
                    }
                    bork::mir::body::StmtKind::Ref(bork::mir::body::RefOp::Clone { dst, src }) if dst.is_bare() => {
                        if let Some(a) = src.place().and_then(|p| ref_target_arena.get(&p.local)).cloned() {
                            ref_target_arena.insert(dst.local, a);
                        }
                    }
                    bork::mir::body::StmtKind::Ref(bork::mir::body::RefOp::Store { slot, value, .. })
                        if slot.local == obj && slot.proj.as_slice() == [bork::mir::body::Proj::Field(field)] =>
                    {
                        if let Some(p) = value.place() {
                            if let Some(bork::mir::body::ArenaTarget::Fresh(id)) = ref_target_arena.get(&p.local) {
                                assert!(
                                    !scoped_arenas.contains(id),
                                    "allowed projected Ref field {field} in `{}` stored scoped arena Fresh({id}):\n{b:?}",
                                    b.name
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        } else {
            // The extra operand is read where the object may not be assigned yet: the structural pass stops first.
            assert!(m.iter().any(|m| m.contains("before it was assigned") || m.contains("moved")), "neither the lease rule nor a structural error: {m:?}");
            blocked_by_structure += 1;
        }
    }
    eprintln!("{rejected} refused by the lease rule, {blocked_by_structure} by the structural pass");
    assert!(rejected > 0, "the lease rule never fired ({blocked_by_structure} candidates stopped by the structural pass)");
}

/// Verifier messages of `fn_name` for a whole source (`S` has the two-`Buf`-field shape of `publish_msgs`).
fn source_msgs(src: &str, fn_name: &str) -> Vec<String> {
    let mut result = bork::frontend::check_allowing_unsafe(src);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let bodies = build_program(&mono, &result.tcx).expect("builds");
    let b = bodies.iter().find(|b| b.name == fn_name).unwrap_or_else(|| panic!("no {fn_name}"));
    verify(b, &result.tcx).into_iter().map(|e| e.message).collect()
}

#[test]
fn rebinding_a_base_local_does_not_revive_a_consumed_field_still_named_by_an_alias() {
    use bork::mir::body::{IntrinsicOp::*, Operand, Place, Proj, Rvalue, StmtKind};
    // alias = this; old = this.buf; grown = grow(old) (not stored back); this = y; this.buf = bufEmpty(); read alias.buf.
    // `alias` still names the old object, whose field still holds the relocated storage.
    let m = buf_mutated("S.grow", |b, y| {
        let (bi, si) = find_intrinsic(b, BufGrow);
        let (grown, bare) = (buf_local(b), buf_local(b));
        let (empty, extra) = (buf_local(b), buf_local(b));
        let this = bork::mir::body::Local(1);
        let decl = b.locals[this.0 as usize].clone();
        b.locals.push(decl);
        let alias = bork::mir::body::Local(b.locals.len() as u32 - 1);
        let _ = bare;
        // The grown buffer is not stored back: drop the builder's `this.buf = grown`, so nothing revives the field.
        let _ = grown;
        b.blocks[bi].stmts.retain(|s| !matches!(&s.kind, StmtKind::Assign(d, _) | StmtKind::Move { dst: d, .. } if !d.is_bare() && d.local == this));
        let field = |l| Place { local: l, proj: vec![Proj::Field(0)] };
        let after = vec![
            StmtKind::Assign(Place::local(alias), Rvalue::Use(Operand::Copy(Place::local(this)))),
            StmtKind::Assign(Place::local(this), Rvalue::Use(Operand::Copy(Place::local(y)))),
            StmtKind::Intrinsic { dst: Some(Place::local(empty)), op: BufEmpty, args: vec![], arena: None },
            StmtKind::Assign(field(this), Rvalue::Use(Operand::Copy(Place::local(empty)))),
            StmtKind::Assign(Place::local(extra), Rvalue::Use(Operand::Copy(field(alias)))),
            StmtKind::Intrinsic { dst: None, op: BufCap, args: vec![Operand::Reborrow(Place::local(extra))], arena: None },
        ];
        let template = b.blocks[bi].stmts[si].clone();
        for (k, kind) in after.into_iter().enumerate() {
            let mut s = template.clone();
            s.kind = kind;
            b.blocks[bi].stmts.insert(si + 1 + k, s);
        }
    });
    assert!(m.iter().any(|m| m.contains("relocated by a grow")), "{m:?}");
}

#[test]
fn two_distinct_objects_of_one_arena_do_not_share_a_buffer_across_field_indices() {
    // `x` and `y` are both allocated in main's arena (`field_store` accepts the owner), and `b` is `y.b` (field 1) stored into
    // `x.a` (field 0): one storage under two fields, different indices.
    let src = "class S {\n    a: Buf<i32>\n    b: Buf<i32>\n}\nfun main(): i32 {\n    unsafe {\n        val x = S(bufEmpty::<i32>(), bufEmpty::<i32>())\n        val y = S(bufEmpty::<i32>(), bufEmpty::<i32>())\n        val b = y.b\n        x.a = move b\n        return 0\n    }\n}\n";
    let m = source_msgs(src, "main");
    assert!(m.iter().any(|m| m.contains(NO_ALIAS)), "{m:?}");
}

/// RFC 0008 8.4 placement, from source: nested loops, `continue`, a loop with no allocation, `return` inside a loop,
/// recursion and a closure call all verify as executable MIR (the verifier recomputes placement from the CFG).
#[test]
fn loops_continue_recursion_and_closure_calls_are_safepoint_clean() {
    let src = r#"
fun fact(n: i32): i32 {
    if (n <= 1) { return 1 }
    return n * fact(n - 1)
}
fun main(): i32 {
    var total = 0
    var i = 0
    while (i < 5) {
        i = i + 1
        if (i == 2) { continue }
        var j = 0
        while (j < 3) {
            j = j + 1
            if (j == 2) { continue }
            total = total + j
        }
        if (total > 100) { return total }
    }
    val add = { -> total + fact(3) }
    return add()
}
"#;
    let mut result = check(src);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let bodies = build_program(&mono, &result.tcx).unwrap();
    assert!(!bodies.is_empty());
    for body in &bodies {
        let errors = verify(body, &result.tcx);
        assert!(errors.is_empty(), "{}: {errors:?}", body.name);
        // Removing any one poll from a body that has loops or calls is caught.
        let polls: Vec<(usize, usize)> = body.blocks.iter().enumerate().flat_map(|(b, k)| k.stmts.iter().enumerate().filter(|(_, s)| s.kind == bork::mir::body::StmtKind::CollectionSafepoint).map(move |(s, _)| (b, s))).collect();
        assert!(!polls.is_empty(), "`{}` has no safepoint at all", body.name);
        for (b, s) in polls {
            let mut cut = body.clone();
            cut.blocks[b].stmts.remove(s);
            assert!(!verify(&cut, &result.tcx).is_empty(), "`{}`: dropping the poll at bb{b}[{s}] went unnoticed", body.name);
        }
    }
}

/// `ArenaRef ?: fallback` (#452): `IsNone` observes without consuming; the Some arm moves the temporary, the None arm drops it once before the fallback runs.
const ELVIS_SNIPPET: &str = "class Node {\n    id: i32\n}\nfun main(): i32 {\n    val a: ArenaRef<Node> = Node(1)\n    val b: ArenaRef<Node> = Node(2)\n    val r = a ?: b\n    return 0\n}\n";

#[test]
fn elvis_on_ref_observes_then_consumes_once_per_path() {
    use bork::mir::body::{Operand, RefOp, Rvalue, StmtKind, TermKind};
    let mut result = bork::frontend::check_allowing_unsafe(ELVIS_SNIPPET);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let mut body = build_program(&mono, &result.tcx).expect("elvis snippet builds").into_iter().find(|b| b.name == "main").unwrap();
    let tcx = result.tcx;
    assert!(verify(&body, &tcx).is_empty());
    let (blk, is_none) = body.blocks.iter().enumerate().find_map(|(i, b)| b.stmts.iter().find_map(|s| match &s.kind {
        StmtKind::Ref(RefOp::IsNone { value, .. }) => Some((i, value.clone())),
        _ => None,
    })).expect("IsNone present");
    let Operand::Copy(l) = is_none else { panic!("IsNone must read without consuming: {is_none:?}") };
    let TermKind::Switch { cases, otherwise, .. } = &body.blocks[blk].term.as_ref().unwrap().kind else { panic!("IsNone block ends in a switch") };
    let (none_b, some_b) = (cases[0].1 .0 as usize, otherwise.0 as usize);
    // the Some arm moves exactly that temporary into the result, and drops nothing
    let moves_l = |b: usize| body.blocks[b].stmts.iter().filter(|s| matches!(&s.kind, StmtKind::Assign(_, Rvalue::Use(Operand::Move(p))) if *p == l)).count();
    let drops = |b: usize| body.blocks[b].stmts.iter().filter(|s| matches!(s.kind, StmtKind::Ref(RefOp::Drop(_)))).count();
    assert_eq!((moves_l(some_b), drops(some_b)), (1, 0));
    // the None arm drops exactly that temporary, once, as its first statement (before the fallback is evaluated), and never moves it
    assert!(matches!(&body.blocks[none_b].stmts[0].kind, StmtKind::Ref(RefOp::Drop(Operand::Move(p))) if *p == l), "{:?}", body.blocks[none_b].stmts[0].kind);
    assert_eq!((drops(none_b), moves_l(none_b)), (1, 0));
    // mutation: without the None-path drop the verifier must object
    body.blocks[none_b].stmts.remove(0);
    assert!(!verify(&body, &tcx).is_empty());
}

/// `lc.parent ?: spare` on a Weak field (#452 review): `IsNone` observes a clone of the field itself, with no `Rehome` in between
/// (a `Rehome` would turn an expired Weak into None before the observation).
#[test]
fn elvis_on_weak_field_observes_the_field_clone_without_rehome() {
    use bork::mir::body::{Operand, RefOp, StmtKind};
    let src = "class Node {\n    id: i32\n    parent: ArenaRef<Node>\n}\nfun f(lc: Node, spare: ArenaRef<Node>): i32 {\n    val r = lc.parent ?: spare\n    return 0\n}\nfun main(): i32 {\n    val p: ArenaRef<Node> = Node(1, None)\n    return f(Node(2, p), p)\n}\n";
    let mut result = bork::frontend::check_allowing_unsafe(src);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let body = build_program(&mono, &result.tcx).expect("builds").into_iter().find(|b| b.name == "f").unwrap();
    assert!(verify(&body, &result.tcx).is_empty());
    let stmts: Vec<_> = body.blocks.iter().flat_map(|b| b.stmts.iter().map(|s| &s.kind)).collect();
    let Some(Operand::Copy(l)) = stmts.iter().find_map(|k| match k { StmtKind::Ref(RefOp::IsNone { value, .. }) => Some(value.clone()), _ => None }) else { panic!("IsNone reads a copy") };
    let cloned_from_field = stmts.iter().any(|k| matches!(k, StmtKind::Ref(RefOp::Clone { dst, src: Operand::Copy(f) }) if *dst == l && !f.proj.is_empty()));
    assert!(cloned_from_field, "IsNone's operand is a clone of the field");
    assert!(!stmts.iter().any(|k| matches!(k, StmtKind::Ref(RefOp::Rehome { .. }))), "no Rehome before the observation");
}

/// #630: the order in which arenas are chosen, for the planner: before the arguments, with the construct around.
#[test]
fn openings_record_the_order_arenas_are_chosen_in() {
    use bork::mir::build::build_program_for_planner;
    use bork::mir::{AllocKind, Body, StmtKind};
    let planner = |source: &str| {
        let mut result = check(source);
        assert!(result.is_ok(), "{:?}", result.diagnostics);
        let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
        let mono = monomorphize(&hir, &mut result.tcx, &report).expect("monomorphizes");
        let main = |bodies: Vec<Body>| bodies.into_iter().find(|b| b.name == "main").unwrap();
        (main(build_program_for_planner(&mono, &result.tcx).unwrap()), main(build_program(&mono, &result.tcx).unwrap()))
    };
    let source = "class H { cb: () -> i32 }\nclass Y { h: H }\nclass B { f: bool }\nfun nop(): i32 { return 0 }\nfun main(): i32 {\n val k = 1\n val g = move (k) { -> k }\n val y = Y(H(g))\n val b = B(nop() == nop())\n return 0\n}\n";
    let (body, executable) = planner(source);
    assert!(executable.openings.is_empty(), "only the planner asks for them");
    // The block of the allocation of `class`, and the construct it is.
    let alloc = |class: &str| {
        body.blocks.iter().enumerate().find_map(|(i, k)| k.stmts.iter().find_map(|s| matches!(&s.kind, StmtKind::Alloc { kind: AllocKind::Object { class: c }, .. } if c == class).then(|| (i as u32, s.node.unwrap())))).unwrap()
    };
    let ((y_block, y), (h_block, h), (b_block, b)) = (alloc("Y"), alloc("H"), alloc("B"));
    let [literal, outer, inner, calls] = &body.openings[..] else { panic!("{:?}", body.openings) };
    assert_eq!((literal.within, literal.block.0), (None, outer.block.0), "the literal of `g`, then `Y`");
    assert_eq!((outer.node, outer.within, outer.block.0), (y, None, y_block), "`Y` before its argument");
    assert_eq!((inner.node, inner.within, inner.block.0), (h, Some(y), h_block));
    assert_eq!((calls.node, calls.within), (b, None));
    assert_ne!(calls.block.0, b_block, "`B` is chosen before the calls in its argument, and allocated after them");
    // Without a closure that captures, nothing is recorded.
    let (body, _) = planner("class H { cb: () -> i32 }\nfun main(): i32 {\n val h = H({ -> 1 })\n return 0\n}\n");
    assert!(body.openings.is_empty(), "{:?}", body.openings);
}
