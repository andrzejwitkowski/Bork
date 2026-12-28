//! M4 of #555: an `FnOnce` cannot be taken out of an object, an enum or an optional. Nothing proves that such a container has one owner, so a second
//! read would make a second handle to one environment.
//!
//! - `k555_*`: the programs that M3 left in `known_555.txt`; `w1_*`..`w8_*`: the routes of the audit. Each is a file of `fixtures/fnonce_fields` that
//!   `docs/mir/data/551/fnonce.py` runs as well, and its first line says where the `FnOnce` is taken from.
//! - `d4_*`: programs that run it once and are refused all the same (D-M4-4). `b*`: ways that other rules close. `c*`: what stays legal.

use bork::frontend::check;

mod common;
use common::check_and_verify_mir;

/// `check`, the LSP and `bork build` refuse `src`, and for nothing but the rule: an `FnOnce` is taken out of `place` (and, in some programs, of another one).
fn taken(name: &str, src: &str, place: &str) {
    let want = format!("cannot take an `FnOnce` out of {place}");
    let said: Vec<String> = check(src).diagnostics.into_iter().map(|d| d.message).collect();
    assert!(!said.is_empty(), "{name}: accepted");
    assert!(said.iter().all(|m| m.contains("cannot take an `FnOnce` out of ")) && said.iter().any(|m| m.contains(&want)), "{name}: expected only `{want}`, got {said:#?}");
    #[cfg(feature = "lsp")]
    {
        // It adds the phase before a message, and the notes after it.
        let shown: Vec<String> = bork::lsp::diagnostics_for_source(src).into_iter().map(|d| d.message.lines().next().unwrap_or_default().to_string()).collect();
        assert_eq!(shown, said.iter().map(|m| format!("type: {m}")).collect::<Vec<_>>(), "{name}: the LSP");
    }
    #[cfg(feature = "codegen")]
    {
        let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("taken_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("p.bork"), src).unwrap();
        let built = std::process::Command::new(env!("CARGO_BIN_EXE_bork")).arg("build").arg("-o").arg(dir.join("p")).arg(dir.join("p.bork")).output().unwrap();
        let stderr = String::from_utf8_lossy(&built.stderr);
        assert_eq!(built.status.code(), Some(1), "{name}: {stderr}");
        assert!(stderr.contains(&want) && !stderr.contains("internal"), "{name}: {stderr}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// The program is accepted, its MIR passes the verifier, and it ends with `exit` without a leak in every configuration.
fn runs(name: &str, src: &str, exit: i32) {
    check_and_verify_mir(name, src);
    #[cfg(feature = "lsp")]
    assert!(bork::lsp::diagnostics_for_source(src).is_empty(), "{name}: the LSP");
    #[cfg(feature = "codegen")]
    common::run_all_modes(name, src, exit);
    let _ = exit;
}

/// Another rule refuses the program, with `needle`.
fn refused(name: &str, src: &str, needle: &str) {
    let said: Vec<String> = check(src).diagnostics.into_iter().map(|d| d.message).collect();
    assert!(said.iter().any(|m| m.contains(needle)), "{name}: expected `{needle}`, got {said:#?}");
}

macro_rules! taken {
    ($($name:ident,)*) => {
        $(#[test]
        fn $name() {
            let src = include_str!(concat!("fixtures/fnonce_fields/", stringify!($name), ".bork"));
            let place = src.lines().next().and_then(|l| l.strip_prefix("// TAKES: ")).expect("the first line says where it is taken from");
            taken(stringify!($name), src, place);
        })*
    };
}

taken! {
    k555_020_parameter_with_a_bound_in_an_fnonce_field_twice,
    k555_041_annotated_local_in_an_fnonce_field_twice,
    k555_042_field_this_twice,
    k555_043_field_this_loop,
    k555_044_field_this_branch_then_again,
    k555_054_field_of_a_local_twice,
    k555_055_field_of_a_local_loop,
    k555_056_field_of_a_local_branch_then_again,
    k555_064_field_of_a_local_in_an_fnonce_field_twice,
    k555_065_field_of_a_field_twice,
    k555_066_field_of_a_field_loop,
    k555_067_field_of_a_field_branch_then_again,
    k555_075_field_of_a_field_in_an_fnonce_field_twice,
    k555_076_field_behind_an_arenaref_twice,
    k555_077_field_behind_an_arenaref_loop,
    k555_078_field_behind_an_arenaref_branch_then_again,
    k555_086_field_behind_a_ref_twice,
    k555_087_field_behind_a_ref_loop,
    k555_088_field_behind_a_ref_branch_then_again,
    k555_096_generic_field_twice,
    k555_097_generic_field_loop,
    k555_098_generic_field_branch_then_again,
    k555_106_generic_field_in_an_fnonce_field_twice,
    k555_117_alias_of_a_field_this_in_an_fnonce_field_twice,
    k555_128_alias_of_a_field_bare_in_an_fnonce_field_twice,
    k555_139_annotated_alias_of_a_field_in_an_fnonce_field_twice,
    k555_150_alias_of_a_field_of_a_local_in_an_fnonce_field_twice,
    w1_arena_ref_from_object,
    w1_block_value,
    w1_closure_then_direct,
    w1_generic_bound_field,
    w1_generic_object_alias,
    w1_object_alias,
    w1_object_in_a_viewed_enum,
    w1_object_in_two_constructors,
    w1_object_passed_inside_fn_closure,
    w1_object_passed_twice,
    w1_ref_inside_fn_closure,
    w1_rw_borrow,
    w1_this_self_after_alias,
    w1_this_self_twice_inside,
    w1_vec_of_refs,
    w2_argument_twice,
    w2_bare_getter,
    w2_constructor_argument,
    w2_field_to_field,
    w2_generic_getter,
    w2_generic_method,
    w2_getter,
    w2_payload_from_field,
    w2_rw_getter,
    w2_two_names,
    w3_arena_ref,
    w3_generic,
    w3_nullable_field,
    w3_ref,
    w4_block_value,
    w4_call_result,
    w4_generic_call,
    w4_generic_enum,
    w4_getter_of_a_nullable_field,
    w4_getter_of_an_enum_field,
    w4_inside_fn_closure,
    w4_moved_after_an_alias,
    w4_nested_pattern,
    w4_nullable_call_result,
    w5_item_from_a_field,
    w5_item_from_a_nullable_field,
    w6_generic_cell_getter,
    w6_nullable_bound,
    w6_open_slot,
    w6_unwrap_or,
    w7_bang_bang,
    w7_bang_bang_bound,
    w7_bang_bang_generic,
    w7_bang_bang_twice,
    w7_elvis,
    w7_elvis_generic,
    w8_cell_of_a_cell,
    w8_nullable_object_returned,
    w8_nullable_object_unwrapped,
    w8_nullable_object_viewed,
    w8_object_from_a_payload,
}

/// `n` in a `Ref`, an `FnOnce` `c` that moves it out, and the ways to hold it.
fn program(items: &str, body: &str) -> String {
    format!(
        "class Node {{ id: i32 }}
fun take(n: Ref<Node>): i32 {{ return if val x = n {{ x.id }} else {{ 0 }} }}
fun once(f: FnOnce() -> i32): i32 {{ return f() }}
fun id<T>(x: T): T {{ return x }}
class K {{
    o: FnOnce() -> i32
    n: i32
}}
class HN {{ o: (FnOnce() -> i32)? }}
class G<T> {{ o: T }}
enum E {{
    A(f: FnOnce() -> i32, n: i32),
    B,
}}
{items}
fun main(): i32 {{
    val n: Ref<Node> = Node(6)
    val c: FnOnce() -> i32 = move {{ -> take(move n) }}
{body}
}}
"
    )
}

// D-M4-4: the payload of an enum or an optional is bound by value, once. Neither a call nor `move` proves one owner, and a literal gets no exception (D3).

#[test]
fn d4_a_payload_bound_by_value_is_refused_also_when_it_runs_once() {
    let pattern = "pattern `g`";
    for (name, items, body) in [
        ("literal", "", "    return when (E.A(move c, 1)) {\n        E.A(g, _) => { g() }\n        E.B => { 0 }\n    }"),
        ("some_literal", "", "    return if val g = (Some(move c)) { g() } else { 0 }"),
        ("moved", "", "    val e = E.A(move c, 1)\n    return when (move e) {\n        E.A(g, _) => { g() }\n        E.B => { 0 }\n    }"),
        ("made_by_a_call", "fun mk(): E { return E.A({ -> 6 }, 1) }", "    return when (mk()) {\n        E.A(g, _) => { g() }\n        E.B => { 0 }\n    }"),
        ("unread", "", "    return when (E.A(move c, 1)) {\n        E.A(g, _) => { 4 }\n        E.B => { 0 }\n    }"),
        (
            "iterator",
            "class Src {\n    left: i32\n}\nimpl Iterator for Src {\n    type Item = FnOnce() -> i32\n    fun next(): (FnOnce() -> i32)? { return None }\n}",
            "    var t = 0\n    for (g in Src(1)) { t = t + g() }\n    return t",
        ),
    ] {
        taken(&format!("d4_{name}"), &program(items, body), pattern);
    }
}

// Ways that other rules close.

#[test]
fn b1_a_view_of_an_fnonce_cannot_be_called_or_passed_on() {
    let when = |value: &str| format!("    val e = E.A(move c, 1)\n    return when e {{\n        E.A(g, _) => {{ {value} }}\n        E.B => {{ 0 }}\n    }}");
    refused("b1_call", &program("", &when("g()")), "`g` is not callable (has type &FnOnce()->i32)");
    refused("b1_pass", &program("", &when("once(g)")), "is borrow &FnOnce()->i32");
    refused("b1_optional", &program("", "    val h = HN(Some(move c))\n    return if val g = h.o { g() } else { 0 }"), "`g` is not callable (has type &FnOnce()->i32)");
    refused("b1_borrow", &program("fun f(e: &E): i32 {\n    return when e {\n        E.A(g, _) => { g() }\n        E.B => { 0 }\n    }\n}", "    val e = E.A(move c, 1)\n    return f(&e)"), "`g` is not callable");
    refused("b1_ref", &program("", "    val r: Ref<E> = E.A(move c, 1)\n    return if val e = r {\n        when e {\n            E.A(g, _) => { g() }\n            E.B => { 0 }\n        }\n    } else { 0 }"), "`g` is not callable");
}

#[test]
fn b3_no_element_holds_an_fnonce() {
    refused("b3_array", &program("", "    val a = [c]\n    return 1"), "array element type");
    refused("b3_array_of_objects", &program("", "    val a = [K(move c, 1)]\n    return 1"), "array element type");
    refused("b3_vec", &program("", "    var v = Vec::<FnOnce() -> i32>()\n    return 1"), "`Vec` element must be");
    refused("b3_vec_of_objects", &program("", "    var v = Vec::<K>()\n    return 1"), "`Vec` element must be");
    refused("b3_vec_of_t", &program("fun f<T>(x: T): T {\n    var v = Vec::<T>()\n    v.push(move x)\n    return v[0]\n}", "    return once(f(move c))"), "`Vec` element must be");
}

#[test]
fn b4_a_borrow_does_not_become_an_owner() {
    refused("b4_deref", &program("fun un<T>(x: &T): T { return x }", "    return once(un(&c))"), "return value has type &T, expected T");
    refused("b4_call", &program("fun ap<F: FnOnce() -> i32>(f: &F): i32 { return f() }", "    return ap(&c)"), "`f` is not callable");
}

#[test]
fn b5_a_type_argument_does_not_launder_the_contract() {
    let lent = "move { -> take(move n) }";
    let laundered = |body: &str| format!("class Node {{ id: i32 }}\nfun take(n: Ref<Node>): i32 {{ return if val x = n {{ x.id }} else {{ 0 }} }}\nclass Cell<T> {{ value: T }}\nenum Slot<T> {{\n    Held(v: T),\n    Empty,\n}}\nfun call(c: &Cell<() -> i32>): i32 {{ return c.value() * 10 + c.value() }}\nfun main(): i32 {{\n    val n: Ref<Node> = Node(6)\n{body}\n}}\n");
    refused("b5_annotated", &laundered(&format!("    val k: Cell<() -> i32> = Cell({lent})\n    return k.value()")), "expected ()->i32");
    refused("b5_borrowed", &laundered(&format!("    val k = Cell({lent})\n    return call(&k)")), "expected &Cell<()->i32>");
    refused("b5_enum", &laundered(&format!("    val s: Slot<() -> i32> = Slot.Held({lent})\n    return 1")), "expected ()->i32");
    refused("b5_optional", &laundered(&format!("    val s: (() -> i32)? = Some({lent})\n    return 1")), "expected ()->i32");
}

/// Neither `check` nor `build` looks into an instance that `main` does not reach, so they agree.
#[test]
fn b7_an_instance_that_is_not_reached_is_not_checked() {
    let src = "class G<T> { o: T }\nfun get<T>(g: &G<T>): T { return g.o }\nfun dead(): i32 {\n    val f: FnOnce() -> i32 = { -> 6 }\n    val g = G(move f)\n    val a: FnOnce() -> i32 = get(&g)\n    return 1\n}\nfun main(): i32 { return 3 }\n";
    runs("b7_not_reached", src, 3);
}

/// With a bound the definition says enough: it is refused where it stands, called or not.
#[test]
fn b8_a_bound_is_enough_to_refuse_the_definition() {
    for (name, body, place) in [
        ("field", "fun go<F: FnOnce() -> i32>(g: G<F>): i32 { return g.o() }", "field `o`"),
        ("optional", "fun go<F: FnOnce() -> i32>(o: F?): i32 {\n    val g = o!!\n    return 1\n}", "an optional with `!!`"),
        ("safe_field", "fun go<F: FnOnce() -> i32>(r: Ref<G<F>>): i32 {\n    val g = r?.o\n    return 1\n}", "field `o`"),
    ] {
        let src = format!("class G<T> {{ o: T }}\n{body}\nfun main(): i32 {{ return 0 }}\n");
        let said: Vec<String> = check(&src).diagnostics.into_iter().map(|d| d.message).collect();
        assert!(said.len() == 1 && said[0].starts_with(&format!("cannot take an `FnOnce` out of {place}")), "{name}: {said:#?}");
    }
}

// What stays legal.

#[test]
fn c1_an_object_with_an_fnonce_is_built_written_and_shared() {
    runs("c1_never_called", &program("", "    val k = K(move c, 4)\n    return k.n"), 4);
    runs("c1_written", &program("", "    val k = K({ -> 1 }, 4)\n    k.o = move c\n    return k.n"), 4);
    runs("c1_alias", &program("", "    val k = K(move c, 4)\n    val j = k\n    return j.n * 10 + k.n"), 44);
    runs("c1_nested", &program("class H { k: K }", "    val h = H(K(move c, 4))\n    return h.k.n"), 4);
    runs("c1_behind_a_ref", &program("", "    val r: Ref<K> = K(move c, 4)\n    return if val k = r {\n        k.o = { -> 7 }\n        k.n\n    } else { 0 }"), 4);
    runs("c1_generic", &program("fun hold<T>(x: T): i32 {\n    val g = G(move x)\n    return 4\n}", "    return hold(move c)"), 4);
}

#[test]
fn c2_a_container_is_copied_and_looked_at() {
    runs("c2_optional_field_read", &program("", "    val h = HN(Some(move c))\n    val o = h.o\n    return 4"), 4);
    runs("c2_optional_field_read_safely", &program("", "    val r: Ref<HN> = HN(Some(move c))\n    val o = r?.o\n    return 4"), 4);
    runs("c2_generic_optional_field_read_safely", &program("class GN<T> { o: T? }\nfun peek<T>(r: Ref<GN<T>>): i32 {\n    val o = r?.o\n    return 4\n}", "    val r: Ref<GN<FnOnce() -> i32>> = GN(Some(move c))\n    return peek(r)"), 4);
    runs("c2_is_none", &program("", "    val h = HN(Some(move c))\n    return if (h.o == None) { 1 } else { 4 }"), 4);
    runs("c2_is_not_none", &program("", "    val h = HN(Some(move c))\n    return if (None != h.o) { 4 } else { 1 }"), 4);
    runs("c2_wildcard", &program("", "    val h = HN(Some(move c))\n    return when h.o {\n        Some(_) => { 4 }\n        None => { 1 }\n    }"), 4);
    runs("c2_the_other_payload", &program("", "    val e = E.A(move c, 4)\n    return when (id(e)) {\n        E.A(_, m) => { m }\n        E.B => { 1 }\n    }"), 4);
    runs("c2_viewed_twice", &program("", "    val f: (FnOnce() -> i32)? = Some(move c)\n    val a = if val g = f { 1 } else { 0 }\n    val b = if val g = f { 1 } else { 0 }\n    return a + b"), 2);
    runs("c2_enum_through_a_call", &program("", "    val e = E.A(move c, 4)\n    return when (id(e)) {\n        E.B => { 1 }\n        d => { 4 }\n    }"), 4);
}

/// `r?.o` copies the optional that is in the field, or makes one around the `FnOnce` that is there. What the field holds decides, not how the class writes it: `T?` with `T` an `FnOnce`
/// and `T` with `T` an `FnOnce?` are the same field.
#[test]
fn c5_an_optional_field_is_copied_however_it_is_declared() {
    let items = |generic: &str| format!("class Maybe<T> {{ o: T? }}\nclass Raw<T> {{ o: T }}\n{generic}");
    const ONCE: &str = "FnOnce() -> i32";
    let whole = |handle: &str, holder: &str, value: &str, then: &str| format!("    val r: {handle}<{holder}> = {value}\n{then}");
    let read = "    val o = r?.o\n    return 4";
    for handle in ["Ref", "ArenaRef"] {
        let (maybe, raw) = (format!("Maybe<{ONCE}>"), format!("Raw<({ONCE})?>"));
        let (in_maybe, in_raw) = ("Maybe(Some(move c))", "Raw(Some(move c))");
        runs(&format!("c5_maybe_{handle}"), &program(&items(""), &whole(handle, &maybe, in_maybe, read)), 4);
        runs(&format!("c5_raw_{handle}"), &program(&items(""), &whole(handle, &raw, in_raw, read)), 4);
        // The type is known on the instance only.
        for (name, field, holder, value) in [("maybe", "Maybe<T>", &maybe, in_maybe), ("raw", "Raw<T?>", &raw, in_raw)] {
            let generic = format!("fun peek<T>(r: {handle}<{field}>): i32 {{\n{read}\n}}");
            runs(&format!("c5_generic_{name}_{handle}"), &program(&items(&generic), &whole(handle, holder, value, "    return peek(r)")), 4);
        }
        // What is in the optional does not come out of it.
        taken(&format!("c5_payload_{handle}"), &program(&items(""), &whole(handle, &raw, in_raw, "    return if val g = (r?.o) { g() } else { 0 }")), "pattern `g`");
        taken(&format!("c5_unwrapped_{handle}"), &program(&items(""), &whole(handle, &raw, in_raw, "    val o = r?.o\n    val g = o!!\n    return g()")), "an optional with `!!`");
        // And an `FnOnce` that is no optional does not get into a new one.
        let once = format!("Raw<{ONCE}>");
        taken(&format!("c5_once_{handle}"), &program(&items(""), &whole(handle, &once, "Raw(move c)", read)), "field `o`");
        let generic = format!("fun peek<T>(r: {handle}<Raw<T>>): i32 {{\n{read}\n}}");
        taken(&format!("c5_generic_once_{handle}"), &program(&items(&generic), &whole(handle, &once, "Raw(move c)", "    return peek(r)")), "field `o`");
    }
    runs("c5_plain", &program(&items(""), &format!("    val b: Raw<({ONCE})?> = Raw(Some(move c))\n    val o = b.o\n    return if (b.o == None) {{ 1 }} else {{ 4 }}")), 4);
}

/// `r?.o` of a `Raw<T>` whose `T` is an optional is an optional in an optional. The rule has nothing to say about it, and it is no way out: code generation has no such value, of an
/// `FnOnce` or of a number.
#[test]
fn b9_an_optional_of_an_optional_is_not_built() {
    for (name, inner, value) in [("fnonce", "(FnOnce() -> i32)?", "Some(move c)"), ("number", "i32?", "Some(3)")] {
        let src = program("class Raw<T> { o: T }\nfun peek<T>(r: Ref<Raw<T>>): i32 {\n    val o = r?.o\n    return 4\n}", &format!("    val r: Ref<Raw<{inner}>> = Raw({value})\n    return peek(r)"));
        assert!(check(&src).is_ok(), "{name}: {:?}", check(&src).diagnostics);
        #[cfg(feature = "codegen")]
        {
            let file = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("b9_{name}_{}.bork", std::process::id()));
            std::fs::write(&file, &src).unwrap();
            let built = std::process::Command::new(env!("CARGO_BIN_EXE_bork")).arg("build").arg("-o").arg(file.with_extension("out")).arg(&file).output().unwrap();
            let stderr = String::from_utf8_lossy(&built.stderr);
            assert!(built.status.code() == Some(1) && stderr.contains("`?.` of an enum field is not supported by codegen yet"), "{name}: {stderr}");
            std::fs::remove_file(&file).unwrap();
        }
    }
}

/// A pattern that is a name alone takes the whole value: that is a move, not a way out of a container.
#[test]
fn c3_a_whole_value_is_bound_once() {
    let arm = "{\n        g => { g() }\n    }";
    runs("c3_call", &program("", &format!("    return when (id(c)) {arm}")), 6);
    runs("c3_moved", &program("", &format!("    return when (move c) {arm}")), 6);
    runs("c3_disjoint", &program("", &format!("    return if (true) {{ when (move c) {arm} }} else {{ when (move c) {arm} }}")), 6);
    runs("c3_a_new_one_each_time", &program("", &format!("    var i = 0\n    var s = 0\n    while (i < 2) {{\n        val d: FnOnce() -> i32 = {{ -> 3 }}\n        s = s + when (move d) {arm}\n        i = i + 1\n    }}\n    return s")), 6);
    refused("c3_twice", &program("", &format!("    val a = when (move c) {arm}\n    val b = when (move c) {arm}\n    return a * 10 + b")), "already moved");
    refused("c3_after", &program("", &format!("    val a = when (move c) {arm}\n    return a * 10 + c()")), "already moved");
    refused("c3_after_a_join", &program("", &format!("    val a = if (true) {{ when (move c) {arm} }} else {{ 0 }}\n    return a * 10 + c()")), "already moved");
    refused("c3_in_a_loop", &program("", &format!("    var i = 0\n    var s = 0\n    while (i < 2) {{\n        s = s + when (move c) {arm}\n        i = i + 1\n    }}\n    return s")), "inside a loop");
}

/// An `Fn` comes out of every container. An `FnMut` has one owner (#583): a field is called where it is, and nothing reads it out.
#[test]
fn c4_an_fn_and_an_fnmut_come_out_of_every_container() {
    let src = |kind: &str, body: &str| {
        // A method that hands the field out is refused for an `FnMut` whether it is called or not.
        let get = if kind.is_empty() { format!("fun get(): {kind}() -> i32 {{ return this.o }}") } else { String::new() };
        format!(
            "class P {{\n    o: {kind}() -> i32\n    {get}\n    fun bare(): i32 {{ return o() }}\n}}\nclass H {{ p: P }}\nclass G<T> {{ o: T }}\nenum E {{\n    A(f: {kind}() -> i32),\n    B,\n}}\nfun id<T>(x: T): T {{ return x }}\nfun get<T>(g: &G<T>): T {{ return g.o }}\nfun main(): i32 {{\n    val c: {kind}() -> i32 = {{ -> 3 }}\n{body}\n}}\n"
        )
    };
    for (tag, kind) in [("fn", ""), ("fnmut", "FnMut")] {
        for (name, body) in [
            ("call", "    val p = P(c)\n    return p.o() + p.o()"),
            ("bare_call", "    val p = P(c)\n    return p.bare() + p.bare()"),
            ("nested", "    val h = H(P(c))\n    return h.p.o() + h.p.o()"),
            ("read", "    val p = P(c)\n    val a = p.o\n    val b = p.get()\n    return a() + b()"),
            ("generic", "    val g = G(c)\n    val a: KIND() -> i32 = get(&g)\n    val b: KIND() -> i32 = get(&g)\n    return a() + b()"),
            ("behind_a_ref", "    val r: Ref<P> = P(c)\n    val a = if val p = r { p.o() } else { 0 }\n    return a + (if val g = (r?.o) { g() } else { 0 })"),
            ("payload", "    val e = E.A(c)\n    val a = when (id(e)) {\n        E.A(g) => { g() + g() }\n        E.B => { 0 }\n    }\n    return a"),
        ] {
            let program = src(kind, &body.replace("KIND", kind));
            if kind.is_empty() || ["call", "bare_call", "nested"].contains(&name) {
                runs(&format!("c4_{tag}_{name}"), &program, 6);
            } else {
                refused(&format!("c4_{tag}_{name}"), &program, "`FnMut`");
            }
        }
    }
}
