//! RFC 0007 3.5: an `FnMut` has one owner and may be called many times (#583).

const HEAD: &str = "class H { cb: FnMut() -> i32 }
class K { h: H }
class M {
    cb: FnMut() -> i32
    fun own(): i32 { return this.cb() + cb() }
}
fun mk(): FnMut() -> i32 {
    var n = 0
    return move (n) { -> n = n + 1
        n }
}
fun apply(g: FnMut() -> i32): i32 { return g() }
";

fn said(body: &str) -> Vec<String> {
    bork::frontend::check(&format!("{HEAD}{body}\n")).diagnostics.into_iter().map(|d| d.message).collect()
}

#[track_caller]
fn refused(body: &str, needle: &str) {
    let messages = said(body);
    assert!(messages.iter().any(|m| m.contains(needle)), "{body}\n{messages:?}");
}

#[track_caller]
fn accepted(body: &str) {
    assert_eq!(said(body), Vec::<String>::new(), "{body}");
}

fn main_of(lines: &str) -> String {
    format!("fun main(): i32 {{\n val t = mk()\n{lines}\n}}")
}

const AFTER: &str = "after move";
const MOVED: &str = "already moved";
const VIEWED: &str = "a closure that borrows it could still call it";

#[test]
fn a_move_leaves_no_alias() {
    refused(&main_of(" val u = t\n return t() + u()"), AFTER);
    refused(&main_of(" val u = t\n val w = move t\n return w() + u()"), MOVED);
    refused(&main_of(" val a = apply(t)\n return a + t()"), AFTER);
    accepted(&main_of(" var s = t()\n var i = 0\n while (i < 3) {\n s = s + t()\n i = i + 1\n }\n return s"));
}

#[test]
fn a_viewed_binding_cannot_be_moved() {
    for moved in ["val w = move t", "val w = t", "val a = apply(t)", "val h = H(t)", "val h = move (t) { -> t() }"] {
        refused(&main_of(&format!(" val g = {{ -> t() }}\n {moved}\n return g()")), VIEWED);
    }
    // The view was made in one branch, or in a block: the binding stays viewed.
    refused(&main_of(" if (true) {\n val g = { -> t() }\n val a = g()\n }\n val w = move t\n return w()"), VIEWED);
    refused(&main_of(" val a = if (true) { apply() { -> t() } } else { 0 }\n val w = move t\n return a + w()"), VIEWED);
    refused("fun give(): FnMut() -> i32 {\n val t = mk()\n val a = apply() { -> t() }\n return t\n}\nfun main(): i32 {\n return 0\n}", VIEWED);
    // Lending twice, then calling the owner, is fine.
    accepted(&main_of(" val a = apply() { -> t() }\n val b = apply() { -> t() }\n return a + b + t()"));
    // The binding is what is viewed, not the name.
    accepted(&main_of(" if (true) {\n val t = mk()\n val a = apply() { -> t() }\n }\n val w = move t\n return w()"));
}

#[test]
fn a_wrapper_does_not_give_a_second_owner() {
    refused(&main_of(" val u = t\n val h = move (t) { -> apply(t) }\n return h() + u()"), MOVED);
    refused(&main_of(" val h = { -> apply(t) }\n return h() + t()"), AFTER);
    refused(&main_of(" val h = move (t) { -> t() }\n return h() + t()"), AFTER);
    refused(&main_of(" val g = { ->\n if (true) { return apply(t) }\n 0 }\n val a = g()\n return a + t()"), AFTER);
}

#[test]
fn a_generic_closure_that_may_run_again_keeps_what_it_captured() {
    let wrap = |closure: &str, then: &str| format!("fun wrap<T>(x: T, run: (T) -> i32): i32 {{\n var n = 0\n val h = {closure}\n {then}\n}}\nfun main(): i32 {{\n return wrap(mk(), {{ g -> g() }})\n}}");
    for closure in ["{ -> run(x) }", "move (x, run) { -> run(x) }", "{ -> n = n + 1\n run(x) }"] {
        refused(&wrap(closure, "return h() * 10 + h()"), "this code may run again");
    }
    // Calling what it captured is fine, and so is moving what is the closure's own.
    accepted("fun run<F: FnMut() -> i32>(f: F): i32 {\n val h = { -> f() }\n return h() + h()\n}\nfun main(): i32 {\n return run(mk())\n}");
}

#[test]
fn a_generic_parameter_is_called_many_times_and_moved_once() {
    accepted("fun run<F: FnMut() -> i32>(f: F): i32 {\n f()\n return f() + f()\n}\nfun main(): i32 {\n return run(mk())\n}");
    refused("fun run<F: FnMut() -> i32>(f: F): i32 {\n val u = f\n return f() + u()\n}\nfun main(): i32 {\n return run(mk())\n}", AFTER);
    refused("class Box<T> { v: T }\nfun take<T>(b: Box<T>): T { return b.v }\nfun main(): i32 {\n val b = Box(mk())\n val f = take(b)\n return f()\n}", "cannot take an `FnMut` out of field `v`");
}

/// PR 601: the closure is `FnOnce` for another reason, so it runs once, but its `x: T` is still only borrowed.
#[test]
fn a_generic_closure_hands_an_fnmut_on_only_when_it_owns_it() {
    let wrap = |head: &str, after: &str| format!("fun wrap<T>(x: T, run: (T) -> i32): i32 {{\n val s = \"a\"\n val h = {head}\n val t = move s\n run(x) }}\n val a = h()\n {after}\n}}\nfun main(): i32 {{\n return wrap(mk(), {{ g -> g() }})\n}}");
    refused(&wrap("{ ->", "return a * 10 + run(x)"), "only borrows it");
    refused(&wrap("{ ->", "return a"), "only borrows it");
    refused(&wrap("move (s, x, run) { ->", "return a"), "already moved into this region as a capture");
    // Handed in as a parameter it is the closure's own, and the outer name is gone.
    let param = |after: &str| format!("fun wrap<T>(x: T, run: (T) -> i32): i32 {{\n val h = {{ y -> run(y) }}\n val a = h(x)\n {after}\n}}\nfun main(): i32 {{\n return wrap(mk(), {{ g -> g() }})\n}}");
    accepted(&param("return a"));
    refused(&param("return a * 10 + run(x)"), "after move");
}

/// The view is judged where its contract is known: on the generic body for a bound `F: FnMut`. A bare `T` cannot be called, and
/// a view of it hands nobody a way to call it, so there is nothing for an instance to add.
#[test]
fn a_view_of_a_generic_parameter_gives_no_second_owner() {
    let generic = |params: &str, body: &str| format!("fun go<{params}>({body}\n}}\nfun main(): i32 {{\n return go(mk())\n}}");
    let bound = |body: &str| generic("F: FnMut() -> i32", &format!("f: F): i32 {{\n {body}"));
    refused(&bound("val g = { -> f() }\n val u = f\n return g() + u()"), VIEWED);
    refused(&bound("val g = { ->\n val h = { -> f() }\n h() }\n val u = f\n return g() + u()"), VIEWED);
    refused(&bound("val g = { ->\n val h = { -> f() }\n val u = move f\n h() + u() }\n return g()"), VIEWED);
    accepted(&bound("val g = { -> f() }\n return g() + g() + f()"));
    // The binding, not the name: the inner `f` is another one.
    accepted(&bound("if (true) {\n val f = mk()\n val g = { -> f() }\n val a = g()\n }\n val u = f\n return u()"));
    // A bare `T`: the body cannot call it through a view, and moving it out of one is refused on the instance.
    accepted("fun go<T>(x: T): i32 {\n val g = { -> val r = &x\n 1 }\n val y = x\n return g()\n}\nfun main(): i32 {\n return go(mk())\n}");
    refused("fun go<T>(x: T, run: (&T) -> i32): i32 {\n val g = { -> run(&x) }\n val y = x\n return g()\n}\nfun main(): i32 {\n return go(mk(), { r -> r() })\n}", "not callable");
    refused("fun go<T>(x: T, run: (T) -> i32): i32 {\n val g = { -> run(x) }\n return g()\n}\nfun main(): i32 {\n return go(mk(), { h -> h() })\n}", "may run again");
}

#[test]
fn an_fnonce_contract_stays_one_call_for_a_literal_that_only_writes() {
    let literal = "{ -> n = n + 1\n n }";
    refused(&format!("fun main(): i32 {{\n var n = 0\n val t: FnOnce() -> i32 = {literal}\n return t() + t()\n}}"), MOVED);
    refused(&format!("fun run<F: FnOnce() -> i32>(f: F): i32 {{\n return f() + f()\n}}\nfun main(): i32 {{\n var n = 0\n return run({literal})\n}}"), MOVED);
    // There is no conversion between the written function types: a `FnMut() -> i32` value is not a `FnOnce() -> i32`.
    refused("fun main(): i32 {\n val t: FnOnce() -> i32 = mk()\n return t()\n}", "expected FnOnce()->i32");
}

#[test]
fn a_field_is_called_where_it_is_but_not_read_out() {
    accepted("fun main(): i32 {\n val h = H(mk())\n val k = K(H(mk()))\n val m = M(mk())\n val j = h\n return h.cb() + j.cb() + k.h.cb() + m.own()\n}");
    refused("fun main(): i32 {\n val h = H(mk())\n val g = h.cb\n return g() + h.cb()\n}", "cannot take an `FnMut` out of field `cb`");
}

#[test]
fn a_vector_or_buffer_holds_no_fnmut() {
    for ty in ["Vec<FnMut() -> i32>", "Vec<FnOnce() -> i32>", "SegVec<FnMut() -> i32>"] {
        refused(&format!("fun f(v: &{ty}) {{}}\nfun main(): i32 {{\n return 0\n}}"), "element must be");
    }
    refused("fun hold<T>(x: T): i32 {\n var v: Vec<T> = vecNew()\n v.push(x)\n return 0\n}\nfun main(): i32 {\n return hold(mk())\n}", "element must be");
    // `SegVec` holds a `SegBuf`: its element is judged on the instance too.
    refused("fun hold<T>(x: T): i32 {\n var v: SegVec<T> = SegVec::<T>()\n v.push(x)\n return 0\n}\nfun main(): i32 {\n return hold(mk())\n}", "element must be");
    accepted("fun main(): i32 {\n var v: Vec<() -> i32> = vecNew()\n v.push({ -> 1 })\n val f = v[0]\n return f()\n}");
}
