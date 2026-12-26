//! M3 / #555 A regression, differential, and qualification tests:
//! - Named `FnOnce` consumption (locals, params, `F: FnOnce`, aliases, branches, loops,
//!   `while` conditions, short-circuit `&&`/`||`/`?:`, coercions, nested captures, generics).
//! - `CallClosure` argument ownership parity with direct calls across all 12 type categories.
//! - Late-inference `Fn -> FnOnce` propagation and fail-closed bound checks.
//! - D-M3-1 fixes: multi-level local aliases (`repro6b`), `Ref<T>`/`AdapRef` parity (`repro7b`),
//!   callee-before-args evaluation order (`repro10`).
//! - M6: a name with an inferred `FnOnce` type is called like one whose type is written down.

use bork::frontend::check;

mod common;
use common::check_and_verify_mir;

fn check_err(name: &str, src: &str, needle: &str) -> String {
    let res = check(src);
    let msgs: Vec<String> = res.diagnostics.iter().map(|d| d.message.clone()).collect();
    assert!(!res.is_ok(), "{name}: expected check FAIL containing `{needle}`, but check PASSED");
    let joined = msgs.join("\n");
    assert!(
        joined.contains(needle),
        "{name}: expected diagnostic containing `{needle}`, got:\n{joined}"
    );
    joined
}

// ============================================================================
// 1. Minimal reproducers (M0 audit) & D-M3-1 fixes
// ============================================================================

#[test]
fn repro1_call_closure_owned_var_arg_rejected_like_direct_call() {
    let closure_src = r#"
fun call_it(g: (Vec<i32>) -> i32): i32 {
    var x = Vec::<i32>()
    x.push(1)
    val r = g(x)
    x.push(2)
    return r * 10 + x.len()
}
fun main(): i32 {
    return call_it({ v -> v.len() })
}
"#;
    let direct_src = r#"
fun eat(v: Vec<i32>): i32 { return v.len() }
fun main(): i32 {
    var x = Vec::<i32>()
    x.push(1)
    val r = eat(x)
    x.push(2)
    return r * 10 + x.len()
}
"#;
    check_err("repro1_direct", direct_src, "use `move x` to pass ownership");
    check_err("repro1_closure", closure_src, "use `move x` to pass ownership");
}

#[test]
fn repro2_fnonce_bound_called_twice_rejected() {
    let src = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun go<F: FnOnce() -> i32>(f: F): i32 { return f() * 10 + f() }
fun main(): i32 {
    val n: Ref<Node> = Node(6)
    return go(move { -> take(move n) })
}
"#;
    check_err("repro2", src, "already moved");
}

#[test]
fn repro2b_fnonce_bound_called_twice_with_fn_arg_still_rejected() {
    // P1-4: parametric F: FnOnce contract must NOT be weakened when called with an Fn closure!
    let src = r#"
fun go<F: FnOnce() -> i32>(f: F): i32 { return f() * 10 + f() }
fun main(): i32 {
    return go({ -> 6 })
}
"#;
    check_err("repro2b_fnonce_bound_with_fn", src, "already moved");
}

#[test]
fn repro3_fnonce_local_alias_duplication_rejected() {
    let src = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun main(): i32 {
    val n: Ref<Node> = Node(6)
    val f: FnOnce() -> i32 = move { -> take(move n) }
    val g = f
    return f() * 10 + g()
}
"#;
    check_err("repro3", src, "already moved");
}

#[test]
fn repro3b_fnonce_single_alias_chain_allowed() {
    let src = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun main(): i32 {
    val n: Ref<Node> = Node(6)
    val f: FnOnce() -> i32 = move { -> take(move n) }
    val g1 = f
    val g2 = g1
    return g2()
}
"#;
    check_and_verify_mir("repro3b_single_alias_chain", src);
}

#[test]
fn repro4b_unconstrained_generic_t_fnonce_helper_rejected() {
    let src = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_twice<T>(x: T, call: (T) -> i32): i32 {
    return call(x) * 10 + call(x)
}
fun main(): i32 {
    val n: Ref<Node> = Node(6)
    val f: FnOnce() -> i32 = move { -> take(move n) }
    return run_twice(f, { g -> invoke(g) })
}
"#;
    check_err("repro4b", src, "FnOnce");
}

#[test]
fn repro4c_unconstrained_generic_t_single_use_fnonce_allowed() {
    let src = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun id<T>(x: T): T { return x }
fun main(): i32 {
    val n: Ref<Node> = Node(6)
    val f: FnOnce() -> i32 = move { -> take(move n) }
    val g: FnOnce() -> i32 = id(f)
    return g()
}
"#;
    check_and_verify_mir("repro4c_id_fnonce", src);
}

#[test]
fn repro6a_fnmut_field_alias_cannot_satisfy_fn_bound() {
    let src = r#"
fun fn2<F: Fn() -> i32>(h: F): i32 { return h() * 10 + h() }
class H {
    on: FnMut(i32) -> i32
    fun run(): i32 {
        val c = { ->
            val g = this.on
            g(1)
        }
        return fn2(c)
    }
}
fun main(): i32 {
    val h = H(move { d -> d + 1 })
    return h.run()
}
"#;
    check_err("repro6a", src, "FnMut");
}

#[test]
fn d_m3_1_repro6b_multi_level_local_alias_cannot_satisfy_fn_bound() {
    let src = r#"
fun fn2<F: Fn() -> i32>(h: F): i32 { return h() * 10 + h() }
fun main(): i32 {
    var x = 1
    val m: FnMut(i32) -> i32 = { d ->
        x = x + d
        x
    }
    val c = { ->
        val g1 = m
        val g2 = g1
        g2(1)
    }
    return fn2(c)
}
"#;
    check_err("repro6b", src, "FnMut");
}

#[test]
fn repro6c_plain_closure_value_read_of_outer_fnonce_cannot_satisfy_fn_bound() {
    let src = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun plainOnce(h: FnOnce() -> i32): i32 { return h() }
fun fn2<F: Fn() -> i32>(h: F): i32 { return h() * 10 + h() }
fun main(): i32 {
    val n: Ref<Node> = Node(6)
    val f: FnOnce() -> i32 = move { -> take(move n) }
    val c = { -> plainOnce(f) }
    return fn2(c)
}
"#;
    check_err("repro6c", src, "FnOnce");

    // Plain (non-move) closure capturing outer FnOnce in-place must lower with Move and verify cleanly in MIR (M20).
    let ok_plain = r#"
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 7 }
    val c: FnOnce() -> i32 = { -> f() }
    return c()
}
"#;
    check_and_verify_mir("plain_closure_capturing_fnonce_verifies_in_mir", ok_plain);
}

#[test]
fn d_m3_1_repro7b_adap_ref_var_matches_arena_ref_direct_and_closure() {
    let src = r#"
class Node { id: i32 }
fun take_adap(r: Ref<Node>): i32 { return if val x = r { x.id } else { 0 } }
fun call_adap(g: (Ref<Node>) -> i32): i32 {
    var r: Ref<Node> = Node(7)
    val a = take_adap(r)
    val b = g(r)
    var c = 0
    {
        // Cross-block read of `var Ref<Node>` without `TransferSink::ArenaRef` must observe
        // Shared via `Ty::is_handle_clone` (kills M3).
        val seen = if val n = r { n.id } else { 0 }
        c = seen + take_adap(r) + g(r)
    }
    return a + b + c
}
fun main(): i32 {
    return call_adap({ r -> take_adap(r) })
}
"#;
    check_and_verify_mir("repro7b_adap_ref_parity", src);
}

#[test]
fn d_m3_1_repro10_callee_evaluated_before_args_no_ice() {
    let src = r#"
fun take_fn(f: (i32) -> i32): i32 { return f(10) }
fun main(): i32 {
    var g: (i32) -> i32 = { x -> x + 1 }
    return g(take_fn(move g))
}
"#;
    check_and_verify_mir("repro10_callee_before_args", src);
}

#[test]
fn repro10b_fnonce_callee_consumed_before_args_rejected() {
    let src = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun pass(h: FnOnce(i32) -> i32): i32 { return h(1) }
fun main(): i32 {
    val n: Ref<Node> = Node(6)
    val f: FnOnce(i32) -> i32 = move { x -> take(move n) + x }
    return f(pass(f))
}
"#;
    check_err("repro10b_fnonce_in_own_arg", src, "already moved");
}

#[test]
fn repro11_late_type_capture_value_read_rejected_as_fn() {
    let src = r#"
class Cell<T> { value: T }
fun plainOnce(h: FnOnce() -> i32): i32 { return h() }
fun fn2<F: Fn() -> i32>(h: F): i32 { return h() * 10 + h() }
fun use_it(h: (FnOnce() -> i32) -> i32): i32 { return h({ -> 6 }) }
fun main(): i32 {
    val c0 = Cell({ p ->
        val c = { -> plainOnce(p) }
        fn2(c)
    })
    return use_it(c0.value)
}
"#;
    check_err("repro11", src, "FnOnce");
}

#[test]
fn repro12_generic_wrap_returning_t_from_fn_closure_rejected_for_fnonce() {
    let src = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun wrap<T>(x: T): () -> T { return move { -> x } }
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun main(): i32 {
    val n: Ref<Node> = Node(6)
    val f: FnOnce() -> i32 = move { -> take(move n) }
    val c = wrap(f)
    val a = c()
    val b = c()
    return invoke(a) * 10 + invoke(b)
}
"#;
    check_err("repro12", src, "FnOnce");
}

// ============================================================================
// 2. Loops (for vs while condition), branches, short-circuit, coercions, &FnOnce
// ============================================================================

#[test]
fn while_condition_consuming_outer_fnonce_rejected() {
    // P0-1 (Rev 2.1): while cond runs repeatedly on every back-edge!
    let src = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun main(): i32 {
    val n: Ref<Node> = Node(6)
    val f: FnOnce() -> i32 = move { -> take(move n) }
    var s = 0
    while (f() > 0) {
        s = s + 1
    }
    return s
}
"#;
    check_err("while_cond_fnonce", src, "loop");
}

#[test]
fn while_condition_generic_t_consuming_outer_fnonce_rejected() {
    let src = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun invoke(h: FnOnce() -> i32): i32 { return h() }
fun spin<T>(x: T, eval: (T) -> i32): i32 {
    var s = 0
    while (eval(x) > 0) {
        s = s + 1
    }
    return s
}
fun main(): i32 {
    val n: Ref<Node> = Node(6)
    val f: FnOnce() -> i32 = move { -> take(move n) }
    return spin(f, { g -> invoke(g) })
}
"#;
    check_err("while_cond_generic_fnonce", src, "loop");
}

#[test]
fn for_iterator_single_eval_consuming_fnonce_allowed_and_loop_local_break_allowed() {
    let src = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun main(): i32 {
    val n0: Ref<Node> = Node(3)
    val limit: FnOnce() -> i32 = move { -> take(move n0) }
    var sum = 0
    for (i in 0..limit()) {
        val ni: Ref<Node> = Node(i)
        val local_f: FnOnce() -> i32 = move { -> take(move ni) }
        if (i == 2) {
            sum = sum + local_f()
            break
        }
        sum = sum + local_f()
    }
    return sum
}
"#;
    check_and_verify_mir("for_iter_and_loop_local_break", src);
}

#[test]
fn short_circuit_and_or_elvis_fnonce_rules() {
    let bad_and_both = r#"
fun main(): i32 {
    val f: FnOnce() -> bool = { -> true }
    val ok = f() && f()
    return if (ok) { 1 } else { 0 }
}
"#;
    check_err("short_circuit_and_both", bad_and_both, "already moved");

    let bad_and_after = r#"
fun main(): i32 {
    val f: FnOnce() -> bool = { -> true }
    val ok = true && f()
    val ok2 = f()
    return if (ok && ok2) { 1 } else { 0 }
}
"#;
    check_err("short_circuit_and_after", bad_and_after, "already moved");

    let generic_short_circuit_bad = r#"
fun invoke(h: FnOnce() -> bool): bool { return h() }
fun check_two<T>(x: T, run: (T) -> bool, flag: bool): i32 {
    val a = flag && run(x)
    val b = run(x)
    return if (a && b) { 1 } else { 0 }
}
fun main(): i32 {
    val f: FnOnce() -> bool = { -> true }
    return check_two(f, { g -> invoke(g) }, true)
}
"#;
    check_err("generic_short_circuit_after", generic_short_circuit_bad, "FnOnce");
}

#[test]
fn fn_coerced_to_fnonce_keeps_source_reusable_and_target_affine() {
    let ok_src = r#"
fun once<F: FnOnce() -> i32>(h: F): i32 { return h() }
fun main(): i32 {
    val c = { -> 5 }
    val a = once(c)
    val b = c()
    val g: FnOnce() -> i32 = c
    val d = g()
    return a + b + d
}
"#;
    check_and_verify_mir("fn_coerced_to_fnonce_ok", ok_src);

    let bad_src = r#"
fun main(): i32 {
    val c = { -> 5 }
    val g: FnOnce() -> i32 = c
    return g() + g()
}
"#;
    check_err("coerced_fnonce_called_twice", bad_src, "already moved");
}

#[test]
fn borrowed_fnonce_cannot_be_called() {
    // Verifies hypothesis §17: &FnOnce is not callable, so borrowing cannot bypass FnOnce consumption.
    let src = r#"
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 6 }
    val r = &f
    return r()
}
"#;
    check_err("borrowed_fnonce_not_callable", src, "not callable");
}

// ============================================================================
// 3. Late inference (P0-2 Rev 2.1): direct & indirect closure upgrade
// ============================================================================

#[test]
fn late_inferred_indirect_nested_closure_rejects_violated_fn_bound() {
    // True late-inferred indirect dependency (kills M14 & M27):
    // `p` stays an unresolved InferVar until `use_it(c0.value)` AFTER `fn2(outer)` has already
    // checked `outer: Fn`! Only `propagate_late_closure_summaries` in `settle_body` upgrades
    // `inner` (`Fn -> FnOnce`) and transitively propagates `outer` (`Fn -> FnOnce`) via `outer -> inner`,
    // then rejects the violated `fn2(outer)` demand.
    let src = r#"
class Cell<T> { value: T }
fun fn2<F: Fn() -> i32>(h: F): i32 { return h() * 10 + h() }
fun use_it(h: (FnOnce() -> i32) -> i32): i32 { return h({ -> 6 }) }
fun main(): i32 {
    val c0 = Cell({ p ->
        val inner = { ->
            val y = p
            1
        }
        val outer = { -> inner() }
        fn2(outer)
    })
    return use_it(c0.value)
}
"#;
    check_err("late_inferred_indirect_nested", src, "FnOnce");
}

#[test]
fn generic_fnonce_occurring_only_in_body_outside_signature_checked() {
    // P1-4: FnOnce occurs ONLY inside body (via projection T::Item = FnOnce), NOT in function signature!
    let src = r#"
trait Maker {
    type Item
    fun make(): Self::Item
}
class BoxMaker { tag: i32 }
impl Maker for BoxMaker {
    type Item = FnOnce() -> i32
    fun make(): FnOnce() -> i32 {
        val t = this.tag
        return move { -> t }
    }
}
fun run_twice<M: Maker>(m: &M, call: (M::Item) -> i32): i32 {
    val x = m.make()
    return call(x) * 10 + call(x)
}
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun main(): i32 {
    val bm = BoxMaker(6)
    return run_twice(&bm, { g -> invoke(g) })
}
"#;
    check_err("generic_fnonce_outside_signature_projection", src, "FnOnce");
}

// ============================================================================
// 4. D-M3-7: AliasInfo::Ambiguous with LocalId shadowing & propagation
// ============================================================================

#[test]
fn d_m3_7_reassigned_callable_var_in_branch_rejected_and_shadowed_val_allowed() {
    let bad_reassigned = r#"
fun fn2<F: Fn() -> i32>(h: F): i32 { return h() * 10 + h() }
class H {
    a: FnMut() -> i32
    b: FnMut() -> i32
    fun run(): i32 {
        val c = { ->
            var g: FnMut() -> i32 = this.a
            if (true) {
                g = this.b
            }
            g()
        }
        return fn2(c)
    }
}
fun main(): i32 {
    val h = H(move { -> 1 }, move { -> 2 })
    return h.run()
}
"#;
    check_err("d_m3_7_branch_reassigned_callable", bad_reassigned, "reassigned");

    let bad_propagated_alias = r#"
fun fn2<F: Fn() -> i32>(h: F): i32 { return h() * 10 + h() }
class H {
    a: FnMut() -> i32
    b: FnMut() -> i32
    fun run(): i32 {
        val c = { ->
            var g: FnMut() -> i32 = this.a
            if (true) {
                g = this.b
            }
            val g2 = g
            g2()
        }
        return fn2(c)
    }
}
fun main(): i32 {
    val h = H(move { -> 1 }, move { -> 2 })
    return h.run()
}
"#;
    check_err("d_m3_7_ambiguous_propagated_alias", bad_propagated_alias, "reassigned");

    let ok_shadowed_inner = r#"
class H {
    a: FnMut() -> i32
    b: FnMut() -> i32
    fun run(): i32 {
        val c = { ->
            var g: FnMut() -> i32 = this.a
            if (true) {
                g = this.b
            }
            if (true) {
                val g = this.a
                g()
            } else {
                0
            }
        }
        return c()
    }
}
fun main(): i32 {
    val h = H(move { -> 1 }, move { -> 2 })
    return h.run()
}
"#;
    check_and_verify_mir("d_m3_7_shadowed_inner_val_allowed", ok_shadowed_inner);
}

// ============================================================================
// 5. Differential tests: Direct call vs CallClosure across all 12 type categories
// ============================================================================

#[test]
fn differential_direct_vs_call_closure_all_12_categories() {
    // Each pair: (name, direct_src, closure_src, should_pass, expected_err_needle)
    let pairs: &[(&str, &str, &str, bool, &str)] = &[
        // 1. Primitive / Copy (`var i32` allowed without move in both)
        (
            "cat1_copy_var",
            "fun f(x: i32): i32 { return x + 1 }\nfun main(): i32 {\n    var a = 5\n    return f(a) + a\n}",
            "fun go(g: (i32) -> i32): i32 {\n    var a = 5\n    return g(a) + a\n}\nfun main(): i32 { return go({ x -> x + 1 }) }",
            true,
            "",
        ),
        // 2. String (`var String` requires move in both)
        (
            "cat2_string_var_no_move",
            "fun f(s: String): i32 { return s.length }\nfun main(): i32 {\n    var s = \"hi\"\n    return f(s)\n}",
            "fun go(g: (String) -> i32): i32 {\n    var s = \"hi\"\n    return g(s)\n}\nfun main(): i32 { return go({ s -> s.length }) }",
            false,
            "use `move s` to pass ownership",
        ),
        (
            "cat2_string_var_move",
            "fun f(s: String): i32 { return s.length }\nfun main(): i32 {\n    var s = \"hi\"\n    return f(move s)\n}",
            "fun go(g: (String) -> i32): i32 {\n    var s = \"hi\"\n    return g(move s)\n}\nfun main(): i32 { return go({ s -> s.length }) }",
            true,
            "",
        ),
        // 3. Class object (`var Node` requires move in both)
        (
            "cat3_object_var_no_move",
            "class N { v: i32 }\nfun f(n: N): i32 { return n.v }\nfun main(): i32 {\n    var n = N(4)\n    return f(n)\n}",
            "class N { v: i32 }\nfun go(g: (N) -> i32): i32 {\n    var n = N(4)\n    return g(n)\n}\nfun main(): i32 { return go({ n -> n.v }) }",
            false,
            "use `move n` to pass ownership",
        ),
        // 4. Vec & SegVec (`var` requires move in both)
        (
            "cat4_segvec_var_no_move",
            "fun f(v: SegVec<i32>): i32 { return v.len() }\nfun main(): i32 {\n    var v = SegVec::<i32>()\n    return f(v)\n}",
            "fun go(g: (SegVec<i32>) -> i32): i32 {\n    var v = SegVec::<i32>()\n    return g(v)\n}\nfun main(): i32 { return go({ v -> v.len() }) }",
            false,
            "use `move v` to pass ownership",
        ),
        // 5. Enum (`var` requires move in both)
        (
            "cat5_enum_var_no_move",
            "enum E { A(v: i32), B }\nfun f(e: E): i32 {\n    return when e {\n        E.A(x) => { x }\n        E.B => { 0 }\n    }\n}\nfun main(): i32 {\n    var e = E.A(3)\n    return f(e)\n}",
            "enum E { A(v: i32), B }\nfun go(g: (E) -> i32): i32 {\n    var e = E.A(3)\n    return g(e)\n}\nfun main(): i32 {\n    return go({ e ->\n        when e {\n            E.A(x) => { x }\n            E.B => { 0 }\n        }\n    })\n}",
            false,
            "use `move e` to pass ownership",
        ),
        // 6. Nullable `i32?` (`var` requires move in both)
        (
            "cat6_nullable_var_no_move",
            "fun f(x: i32?): i32 { return if val v = x { v } else { 0 } }\nfun main(): i32 {\n    var x: i32? = 3\n    return f(x)\n}",
            "fun go(g: (i32?) -> i32): i32 {\n    var x: i32? = 3\n    return g(x)\n}\nfun main(): i32 { return go({ x -> if val v = x { v } else { 0 } }) }",
            false,
            "use `move x` to pass ownership",
        ),
        // 7. Array (`var [i32; 2]` requires move; nested `[[ArenaRef<N>; 1]; 1]` wraps objects!)
        (
            "cat7_array_var_no_move",
            "fun f(a: [i32; 2]): i32 { return a[0] }\nfun main(): i32 {\n    var a = [1, 2]\n    return f(a)\n}",
            "fun go(g: ([i32; 2]) -> i32): i32 {\n    var a = [1, 2]\n    return g(a)\n}\nfun main(): i32 { return go({ a -> a[0] }) }",
            false,
            "use `move a` to pass ownership",
        ),
        (
            "cat7_array_arena_ref_wrap",
            "class N { v: i32 }\nfun f(a: [ArenaRef<N>; 1]): i32 { return 1 }\nfun main(): i32 {\n    var n = N(2)\n    return f([n]) + n.v\n}",
            "class N { v: i32 }\nfun go(g: ([ArenaRef<N>; 1]) -> i32): i32 {\n    var n = N(2)\n    return g([n]) + n.v\n}\nfun main(): i32 { return go({ a -> 1 }) }",
            true,
            "",
        ),
        // 8. Ref<T> (`var Ref<N>` allowed without move — clones handle in both!)
        (
            "cat8_adap_ref_var",
            "class N { v: i32 }\nfun f(r: Ref<N>): i32 { return if val x = r { x.v } else { 0 } }\nfun main(): i32 {\n    var r: Ref<N> = N(7)\n    return f(r) + f(r)\n}",
            "class N { v: i32 }\nfun go(g: (Ref<N>) -> i32): i32 {\n    var r: Ref<N> = N(7)\n    return g(r) + g(r)\n}\nfun main(): i32 { return go({ r -> if val x = r { x.v } else { 0 } }) }",
            true,
            "",
        ),
        // 9. ArenaRef<T> (`var ArenaRef<N>` allowed; `var N` implicitly wrapped)
        (
            "cat9_arena_ref_wrap_var",
            "class N { v: i32 }\nfun f(r: ArenaRef<N>): i32 { return if val x = r { x.v } else { 0 } }\nfun main(): i32 {\n    var n = N(7)\n    return f(n) + n.v\n}",
            "class N { v: i32 }\nfun go(g: (ArenaRef<N>) -> i32): i32 {\n    var n = N(7)\n    return g(n) + n.v\n}\nfun main(): i32 { return go({ r -> if val x = r { x.v } else { 0 } }) }",
            true,
            "",
        ),
        // 10. Borrows `&T` / `&rw T` (exclusive &rw enforced in both)
        (
            "cat10_borrow_rw_ok",
            "class N { v: i32 }\nfun f(n: &rw N): i32 {\n    n.v = n.v + 1\n    return n.v\n}\nfun main(): i32 {\n    var n = N(5)\n    return f(&rw n)\n}",
            "class N { v: i32 }\nfun go(g: (&rw N) -> i32): i32 {\n    var n = N(5)\n    return g(&rw n)\n}\nfun main(): i32 {\n    return go({ n ->\n        n.v = n.v + 1\n        n.v\n    })\n}",
            true,
            "",
        ),
        // 11a. Closure `Fn` (`var` requires move in both)
        (
            "cat11a_fn_var_no_move",
            "fun f(h: () -> i32): i32 { return h() }\nfun main(): i32 {\n    var c: () -> i32 = { -> 3 }\n    return f(c)\n}",
            "fun go(g: (() -> i32) -> i32): i32 {\n    var c: () -> i32 = { -> 3 }\n    return g(c)\n}\nfun main(): i32 { return go({ h -> h() }) }",
            false,
            "use `move c` to pass ownership",
        ),
        // 11b. Closure `FnOnce` (passing twice rejected in both even for `val`!)
        (
            "cat11b_fnonce_val_twice",
            "fun f(a: FnOnce() -> i32, b: FnOnce() -> i32): i32 { return a() + b() }\nfun main(): i32 {\n    val c: FnOnce() -> i32 = { -> 3 }\n    return f(c, c)\n}",
            "fun go(g: (FnOnce() -> i32, FnOnce() -> i32) -> i32): i32 {\n    val c: FnOnce() -> i32 = { -> 3 }\n    return g(c, c)\n}\nfun main(): i32 { return go({ a, b -> a() + b() }) }",
            false,
            "already moved",
        ),
        // 12. Generic `T` (`var x: T` requires move in both!)
        (
            "cat12_generic_t_var_no_move",
            "fun f<T>(x: T): i32 { return 1 }\nfun h<T>(var x: T): i32 { return f(x) }\nfun main(): i32 { return 0 }",
            "fun h<T>(var x: T, g: (T) -> i32): i32 { return g(x) }\nfun main(): i32 { return 0 }",
            false,
            "use `move x` to pass ownership",
        ),
    ];

    for &(name, direct, closure, should_pass, needle) in pairs {
        if should_pass {
            check_and_verify_mir(&format!("{name}_direct"), direct);
            check_and_verify_mir(&format!("{name}_closure"), closure);
        } else {
            check_err(&format!("{name}_direct"), direct, needle);
            check_err(&format!("{name}_closure"), closure, needle);
        }
    }
}

// ============================================================================
// 6. M6 of #555: an `FnOnce` whose type is inferred is called like one whose type is written down
// ============================================================================

/// What becomes of a program: it ends with this exit code, or it is refused with this text.
#[derive(Clone, Copy)]
enum Outcome {
    Exit(i32),
    Refused(&'static str),
}

fn ends(name: &str, src: &str, want: Outcome) {
    match want {
        Outcome::Refused(needle) => drop(check_err(name, src, needle)),
        Outcome::Exit(exit) => {
            check_and_verify_mir(name, src);
            #[cfg(feature = "codegen")]
            common::run_all_modes(name, src, exit);
            let _ = exit;
        }
    }
}

/// The body of a function whose parameter `P` is an `FnOnce` that owns a `Ref` and gives 6 (`FnOnce(i32)`: 6 more than it gets). The last line is the result.
const ONCE_SHAPES: &[(&str, &str, Outcome)] = &[
    ("once", "P()", Outcome::Exit(6)),
    ("twice", "P() * 10 + P()", Outcome::Refused("already moved")),
    ("alias", "val g = P\ng()", Outcome::Exit(6)),
    ("alias_twice", "val g = P\ng() * 10 + g()", Outcome::Refused("already moved")),
    ("alias_then_the_name", "val g = P\ng() * 10 + P()", Outcome::Refused("already moved")),
    ("shadowed", "val a = P()\nval P = { -> 2 }\na * 10 + P() + P()", Outcome::Exit(64)),
    ("shadowed_in_a_block", "val a = if (true) {\n    val P: () -> i32 = { -> 2 }\n    P() + P()\n} else { 0 }\na * 10 + P()", Outcome::Exit(46)),
    ("one_call_in_each_branch", "if (true) { P() } else { P() }", Outcome::Exit(6)),
    ("branch_that_returns", "if (false) { return P() }\nP()", Outcome::Exit(6)),
    ("branch_then_again", "val a = if (true) { P() } else { 0 }\na * 10 + P()", Outcome::Refused("already moved")),
    ("while_body", "var s = 0\nvar i = 0\nwhile (i < 2) {\n    s = s + P()\n    i = i + 1\n}\ns", Outcome::Refused("inside a loop")),
    ("while_condition", "var s = 0\nwhile (P() < 6) { s = s + 1 }\ns", Outcome::Refused("inside a loop")),
    ("for_body", "var s = 0\nfor (i in 0..2) { s = s + P() }\ns", Outcome::Refused("inside a loop")),
    // A move is for good, also of a `var` that gets another value (`p1_6_reinit_fnonce_var_after_move_and_branch_reinit_rules`).
    ("assigned_again", "var g = P\nval a = g()\ng = { -> 2 }\na * 10 + g()", Outcome::Refused("after move")),
    ("in_an_fnonce", "plainOnce({ -> P() })", Outcome::Exit(6)),
    ("in_a_closure_in_a_closure", "plainOnce({ -> plainOnce({ -> P() }) })", Outcome::Exit(6)),
    ("in_a_closure_and_outside", "val c = { -> P() }\nc() * 10 + P()", Outcome::Refused("already moved")),
    ("in_an_fn", "fn2({ -> P() })", Outcome::Refused("the closure is `FnOnce`")),
    ("handed_to_a_type_parameter", "once(P)", Outcome::Exit(6)),
    ("handed_on_and_called", "once(P) * 10 + P()", Outcome::Refused("already moved")),
    ("bound_by_a_pattern", "when (move P) {\n    g => { g() }\n}", Outcome::Exit(6)),
    ("short_circuit", "val ok = true || P() == 6\nif (ok) { 1 } else { 0 }", Outcome::Exit(1)),
    ("short_circuit_then_again", "val ok = true || P() == 6\nP()", Outcome::Refused("already moved")),
    // The type of what a generic function gives back is found as late.
    ("through_a_generic_function", "val g = id(P)\ng()", Outcome::Exit(6)),
    ("through_a_generic_function_twice", "val g = id(P)\ng() * 10 + g()", Outcome::Refused("already moved")),
    ("through_a_generic_function_in_a_loop", "val g = id(P)\nvar s = 0\nfor (i in 0..2) { s = s + g() }\ns", Outcome::Refused("inside a loop")),
];

/// The callee comes first, then its arguments, from the left. `log` has a digit for each as it is evaluated.
const ONCE_ORDER_SHAPES: &[(&str, &str, Outcome)] = &[
    ("argument_after_the_callee", "var log = 1\nval b = { ->\n    log = log * 10 + 2\n    log\n}\nP(b())", Outcome::Exit(18)),
    ("the_callee_in_its_own_argument", "P(P(1))", Outcome::Refused("already moved")),
    ("moved_by_an_argument", "P(plainOnce1(move P))", Outcome::Refused("already moved")),
];

fn once_program(shape: &str, takes_a_number: bool, written_down: bool) -> String {
    let (ty, arg, once, user) = if takes_a_number { ("FnOnce(i32) -> i32", "x -> x + take(move n)", "plainOnce1", "use1") } else { ("FnOnce() -> i32", "-> take(move n)", "plainOnce", "use") };
    let body = |tail: &str| {
        let mut lines: Vec<String> = shape.replace('P', "p").lines().map(|l| format!("        {l}\n")).collect();
        // The result may be a `when` over some lines.
        let last = lines.iter().rposition(|l| !l.starts_with("         ") && !l.trim_start().starts_with('}')).unwrap();
        lines[last] = lines[last].replacen("        ", &format!("        {tail}"), 1);
        lines.concat()
    };
    let main = if written_down {
        format!("fun go(p: {ty}): i32 {{\n{}}}\nfun main(): i32 {{ return {user}({{ p -> go(p) }}) }}\n", body("return "))
    } else {
        // Nothing says what `p` is when the closure starts; the call in the branch does.
        format!("fun main(): i32 {{\n    val c = Cell({{ p ->\n        if (false) {{ return {once}(p) }}\n{}    }})\n    return {user}(c.value)\n}}\n", body(""))
    };
    let lent = |arg: &str| format!("{{\n    val n: Ref<Node> = Node(6)\n    return h(move {{ {arg} }})\n}}\n");
    format!(
        "class Node {{ id: i32 }}\nclass Cell<T> {{ value: T }}\nfun take(n: Ref<Node>): i32 {{ return if val x = n {{ x.id }} else {{ 0 }} }}\nfun id<T>(x: T): T {{ return x }}
fun plainOnce(h: FnOnce() -> i32): i32 {{ return h() }}\nfun plainOnce1(h: FnOnce(i32) -> i32): i32 {{ return h(1) }}
fun once<F: FnOnce() -> i32>(h: F): i32 {{ return h() }}\nfun fn2<F: Fn() -> i32>(h: F): i32 {{ return h() * 10 + h() }}
fun {user}(h: ({ty}) -> i32): i32 {}{main}",
        lent(arg)
    )
}

#[test]
fn an_inferred_fnonce_is_called_like_one_that_is_written_down() {
    for (shapes, takes_a_number) in [(ONCE_SHAPES, false), (ONCE_ORDER_SHAPES, true)] {
        for &(name, shape, want) in shapes {
            for (how, written_down) in [("written", true), ("inferred", false)] {
                ends(&format!("m6_{name}_{how}"), &once_program(shape, takes_a_number, written_down), want);
            }
        }
    }
}

/// Later is too late: at the call the type has to be known, for an `FnOnce` as for any other.
#[test]
fn a_call_before_the_type_is_known_is_still_refused() {
    let src = "class Cell<T> { value: T }\nfun use(h: (FnOnce() -> i32) -> i32): i32 { return h({ -> 6 }) }\nfun main(): i32 {\n    val c = Cell({ p ->\n        val a = p()\n        val g: FnOnce() -> i32 = p\n        a\n    })\n    return use(c.value)\n}\n";
    check_err("m6_known_after_the_call", src, "its type is not known here");
}

/// `FnOnce` is found for a type parameter on the instance only: `g` is called once there, and twice.
#[test]
fn an_inferred_fnonce_of_a_type_parameter_is_called_once() {
    let src = |calls: &str| {
        format!("fun id<T>(x: T): T {{ return x }}\nfun go<F: FnOnce() -> i32>(f: F): i32 {{\n    val g = id(f)\n    return {calls}\n}}\nfun main(): i32 {{ return go({{ -> 6 }}) }}\n")
    };
    ends("m6_bound_once", &src("g()"), Outcome::Exit(6));
    ends("m6_bound_twice", &src("g() + g()"), Outcome::Refused("already moved"));
}

// ============================================================================
// 7. Runtime, debug-runtime, and lease audit qualification (codegen)
// ============================================================================

#[cfg(feature = "codegen")]
mod runtime_qual {
    use super::common::{parse_audit_report, run_all_modes};
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    #[test]
    fn runtime_repro10_callee_before_args_and_side_effect_order() {
        let src = r#"
fun take_fn(f: (i32) -> i32): i32 { return f(10) }
fun main(): i32 {
    var g: (i32) -> i32 = { x -> x + 1 }
    return g(take_fn(move g))
}
"#;
        // g(10) = 11, then old g(11) = 12
        run_all_modes("repro10", src, 12);
    }

    #[test]
    fn runtime_reassigned_var_callee_invokes_pre_arg_closure() {
        let src = r#"
fun main(): i32 {
    var g: (i32) -> i32 = { x -> x + 10 }
    val swap: FnMut() -> i32 = { ->
        g = { x -> x + 100 }
        5
    }
    // Left-to-right: callee evaluated BEFORE args -> old g(5) == 15, then new g(1) == 101 -> 116
    val a = g(swap())
    val b = g(1)
    return a + b
}
"#;
        run_all_modes("eval_order_var_reassigned", src, 116);
    }

    #[test]
    fn runtime_adap_ref_call_closure_and_fnonce_lease_audit() {
        let src = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun call_adap(g: (Ref<Node>) -> i32): i32 {
    var r: Ref<Node> = Node(7)
    val a = take(r)
    val b = g(r)
    return a + b
}
fun main(): i32 {
    val n: Ref<Node> = Node(10)
    val f: FnOnce() -> i32 = move { -> take(move n) }
    val g1 = f
    val g2 = g1
    return call_adap({ r -> take(r) }) + g2()
}
"#;
        // 7 + 7 + 10 = 24
        run_all_modes("adap_ref_and_fnonce", src, 24);
    }

    // ========================================================================
    // P0-4 (INV-3.9): field callee evaluation order before arguments
    // ========================================================================

    #[test]
    fn runtime_p0_4_field_callee_evaluated_before_mutating_arg() {
        let src = r#"
class H { cb: (i32) -> i32 }
fun main(): i32 {
    val h = H({ x -> x + 10 })
    val swap: FnMut() -> i32 = { ->
        h.cb = { x -> x + 100 }
        5
    }
    // Left-to-right: h.cb loaded BEFORE swap() -> old h.cb(5) == 15, then new h.cb(1) == 101 -> 116
    val a = h.cb(swap())
    val b = h.cb(1)
    return a + b
}
"#;
        run_all_modes("p0_4_field_mut_cb", src, 116);
    }

    #[test]
    fn runtime_p0_4_field_callee_evaluated_before_mutating_receiver() {
        let src = r#"
class H { cb: (i32) -> i32 }
fun main(): i32 {
    var h = H({ x -> x + 10 })
    val swap: FnMut() -> i32 = { ->
        h = H({ x -> x + 100 })
        5
    }
    // Left-to-right: h.cb loaded from old H BEFORE swap() replaces h -> 15 + 101 = 116
    val a = h.cb(swap())
    val b = h.cb(1)
    return a + b
}
"#;
        run_all_modes("p0_4_field_mut_recv", src, 116);
    }

    #[test]
    fn runtime_p0_4_ref_and_arena_ref_receiver_field_callee_before_arg() {
        let src = r#"
class H { cb: (i32) -> i32 }
fun run_ref(): i32 {
    var r: Ref<H> = H({ x -> x + 10 })
    val swap: FnMut() -> i32 = { ->
        if val y = r { y.cb = { x -> x + 100 } }
        5
    }
    val a = if val x = r { x.cb(swap()) } else { 0 }
    val b = if val x = r { x.cb(1) } else { 0 }
    return a + b
}
fun run_arena(): i32 {
    var r: ArenaRef<H> = H({ x -> x + 10 })
    val swap: FnMut() -> i32 = { ->
        if val y = r { y.cb = { x -> x + 100 } }
        5
    }
    val a = if val x = r { x.cb(swap()) } else { 0 }
    val b = if val x = r { x.cb(1) } else { 0 }
    return a + b
}
fun main(): i32 {
    return run_ref() + run_arena()
}
"#;
        // 116 + 116 = 232 (i32 exit code wraps mod 256, 232 fits cleanly!)
        run_all_modes("p0_4_ref_arena_recv", src, 232);
    }

    #[test]
    fn runtime_p0_4_nested_field_callee_before_mutating_arg() {
        // Documented base miscompile (before PR #561): returned 206 instead of 116 because `swap()`
        // ran before loading `o.inner.cb`. Temporarily rejected with a clean user diagnostic under
        // Option A until issue #562 (Option C) proves multi-level/rooted callee provenance.
        let src = r#"
class Inner { cb: (i32) -> i32 }
class Outer { inner: Inner }
fun main(): i32 {
    val o = Outer(Inner({ x -> x + 10 }))
    val swap: FnMut() -> i32 = { ->
        o.inner.cb = { x -> x + 100 }
        5
    }
    val a = o.inner.cb(swap())
    val b = o.inner.cb(1)
    return a + b
}
"#;
        let check_res = super::check(src);
        assert!(
            check_res.diagnostics.iter().any(|d| d.message.contains("#562") && !d.message.contains("internal error")),
            "expected clean #562 diagnostic in bork check, got: {:?}",
            check_res.diagnostics
        );
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("m3_qual_p0_4_nested_rejected_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("main.bork");
        let out = dir.join("main");
        fs::write(&path, src).expect("write");
        let cli_check = Command::new(env!("CARGO_BIN_EXE_bork"))
            .arg(path.to_str().unwrap())
            .output()
            .expect("bork check");
        assert!(!cli_check.status.success(), "bork check CLI must reject #562 case");
        let cli_check_err = String::from_utf8_lossy(&cli_check.stderr);
        assert!(
            cli_check_err.contains("#562") && !cli_check_err.contains("internal error"),
            "bork check CLI must emit clean #562 diagnostic, got: {cli_check_err}"
        );
        let build = Command::new(env!("CARGO_BIN_EXE_bork"))
            .args(["build", path.to_str().unwrap(), "-o", out.to_str().unwrap()])
            .output()
            .expect("bork build");
        assert!(!build.status.success(), "bork build must reject #562 case");
        let stderr = String::from_utf8_lossy(&build.stderr);
        assert!(
            stderr.contains("#562") && !stderr.contains("internal error"),
            "bork build must match bork check with clean #562 diagnostic, got: {stderr}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_p0_4_nested_field_workaround_and_pure_arg_lease_audit() {
        let src_bind_inner = r#"
class Inner { cb: (i32) -> i32 }
class Outer { inner: Inner }
fun main(): i32 {
    val o = Outer(Inner({ x -> x + 10 }))
    val swap: FnMut() -> i32 = { ->
        o.inner.cb = { x -> x + 100 }
        5
    }
    val inner = o.inner
    val a = inner.cb(swap())
    val b = o.inner.cb(1)
    return a + b
}
"#;
        run_all_modes("p0_4_workaround_mut_cb", src_bind_inner, 116);

        let src_replace_gc = r#"
class Inner { cb: (i32) -> i32 }
class Outer { inner: Inner }
class Junk { x: i32 }
fun churn(): i32 {
    var acc = 0
    for (i in 0..200) {
        val j = Junk(i)
        acc = acc + j.x
    }
    return acc
}
fun main(): i32 {
    val o = Outer(Inner({ x -> x + 10 }))
    val swap: FnMut() -> i32 = { ->
        o.inner = Inner({ x -> x + 100 })
        val _c = churn()
        5
    }
    val inner = o.inner
    val a = inner.cb(swap())
    val b = o.inner.cb(1)
    return a + b
}
"#;
        run_all_modes("p0_4_workaround_replace_gc", src_replace_gc, 116);

        let src_ref_field = r#"
class Inner { cb: (i32) -> i32 }
class Outer { inner: Ref<Inner> }
fun main(): i32 {
    val o = Outer(Inner({ x -> x + 10 }))
    val swap: FnMut() -> i32 = { ->
        if val y = o.inner { y.cb = { x -> x + 100 } }
        5
    }
    val a = if val inner = o.inner { inner.cb(swap()) } else { 0 }
    val b = if val inner = o.inner { inner.cb(1) } else { 0 }
    return a + b
}
"#;
        run_all_modes("p0_4_workaround_ref_field", src_ref_field, 116);

        let src_pure = r#"
class Cell<T> { value: T }
fun main(): i32 {
    val c: Cell<Cell<(i32) -> i32>> = Cell(Cell({ x -> x + 10 }))
    val n = 5
    return c.value.value(n) + c.value.value(1)
}
"#;
        run_all_modes("p0_4_nested_pure_arg", src_pure, 26);
    }

    #[test]
    fn runtime_p0_4_env_closure_survives_real_gc_collection() {
        // Item 11: old closure holds a real managed environment capturing Ref<Node> / ArenaRef<Node>;
        // callee is loaded before arg; arg replaces `h.cb` AND triggers a real collection safepoint!
        let src = r#"
class Node {
    id: i32
    peer: Ref<Node>
}
class H { cb: (i32) -> i32 }
fun make_cycle(v: i32): i32 {
    val a = Node(v, None)
    val b = Node(v + 1, None)
    a.peer = b
    b.peer = a
    return a.id
}
fun main(): i32 {
    val n_ref: Ref<Node> = Node(10, None)
    val n_arena: ArenaRef<Node> = Node(20, None)
    val h = H(move (n_ref, n_arena) { x ->
        val r = if val a = n_ref { a.id } else { 0 }
        val q = if val b = n_arena { b.id } else { 0 }
        x + r + q
    })
    val swap: FnMut() -> i32 = { ->
        h.cb = { x -> x + 100 }
        println(1001)
        var acc = 0
        for (i in 0..8) {
            acc = acc + make_cycle(i)
        }
        val _sink = acc
        println(1002)
        5
    }
    // Old closure: 5 + 10 + 20 = 35; new closure: 1 + 100 = 101 -> 136.
    val a = h.cb(swap())
    val b = h.cb(1)
    return a + b
}
"#;
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("m3_qual_p0_4_env_gc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("main.bork");
        fs::write(&input, src).unwrap();
        let bin = dir.join("bin_debug");
        let out = Command::new(env!("CARGO_BIN_EXE_bork"))
            .args(["build", "-g", "-o", bin.to_str().unwrap(), input.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "build failed:\n{}", String::from_utf8_lossy(&out.stderr));

        for policy in ["off", "tracing", "rc", "rc-hybrid"] {
            let mut cmd = Command::new(&bin);
            cmd.env_remove("BORK_ADAPTIVE_GC")
                .env_remove("BORK_ADAPTIVE_GC_EAGER")
                .env("BORK_LEASE_AUDIT", "1")
                .env("BORK_ARENA_STATS", "1")
                .env("BORK_ARENA_SNAPSHOT_ON", "1001,1002")
                .env("BORK_ADAPTIVE_GC", policy);
            if policy != "off" {
                cmd.env("BORK_ADAPTIVE_GC_EAGER", "1");
            }
            let res = cmd.output().unwrap();
            let stderr = String::from_utf8_lossy(&res.stderr);
            assert_eq!(res.status.code(), Some(136), "policy={policy} wrong exit, stderr:\n{stderr}");
            let audit = parse_audit_report(&stderr).unwrap_or_else(|e| panic!("policy={policy} lease audit failed: {e}\n{stderr}"));
            if policy != "off" {
                let stats_line = stderr.lines().find(|l| l.starts_with("bork gc stats:")).expect("gc stats line");
                let cols: u64 = stats_line
                    .split_whitespace()
                    .find_map(|tok| tok.strip_prefix("collections="))
                    .expect("collections=")
                    .parse()
                    .unwrap();
                assert!(cols > 0, "policy={policy} expected real collection (collections > 0), got: {stats_line}");
                // Prove collections actually fired inside the callee-to-call window (between markers 1001 and 1002).
                let sum_analyses = |marker: &str| -> u64 {
                    let needle = format!("bork gc work: at={marker} ");
                    stderr
                        .lines()
                        .filter(|l| l.starts_with(&needle))
                        .map(|l| {
                            l.split_whitespace()
                                .find_map(|t| t.strip_prefix("analyses="))
                                .expect("analyses=")
                                .parse::<u64>()
                                .unwrap()
                        })
                        .sum()
                };
                let a1 = sum_analyses("1001");
                let a2 = sum_analyses("1002");
                assert!(
                    a2 > a1,
                    "policy={policy} expected GC analyses inside [1001..1002] callee-to-call window, got {a1} -> {a2}\n{stderr}"
                );
                assert_eq!(audit["outstanding"], 0, "policy={policy} leaked leases: {audit:?}\n{stderr}");
                eprintln!("p0_4_env_gc policy={policy} window_analyses={a1}->{a2} outstanding={} {stats_line}", audit["outstanding"]);
            } else {
                // `make_cycle` creates 8 2-node reference cycles; with adaptive GC off, those 16 leases remain uncollected.
                assert_eq!(audit["outstanding"], 16, "policy=off unexpected outstanding: {audit:?}\n{stderr}");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn p0_4_is_pure_arg_conservative_on_non_prim_args() {
        let non_pure_cases: &[(&str, &str)] = &[
            (
                "ref_arg",
                "class N { v: i32 }\nclass I { cb: (Ref<N>) -> i32 }\nclass O { i: I }\nfun main(): i32 {\n    val o = O(I({ r -> if val x = r { x.v } else { 0 } }))\n    val r: Ref<N> = N(1)\n    return o.i.cb(r)\n}\n",
            ),
            (
                "borrow_arg",
                "class N { v: i32 }\nclass I { cb: (&N) -> i32 }\nclass O { i: I }\nfun main(): i32 {\n    val o = O(I({ r -> r.v }))\n    val n = N(1)\n    return o.i.cb(&n)\n}\n",
            ),
            (
                "move_obj_arg",
                "class N { v: i32 }\nclass I { cb: (N) -> i32 }\nclass O { i: I }\nfun main(): i32 {\n    val o = O(I({ r -> r.v }))\n    val n = N(1)\n    return o.i.cb(move n)\n}\n",
            ),
            (
                "string_local_arg",
                "class I { cb: (String) -> i32 }\nclass O { i: I }\nfun main(): i32 {\n    val o = O(I({ s -> s.len() }))\n    val s = \"hi\"\n    return o.i.cb(s)\n}\n",
            ),
            (
                "obj_local_arg",
                "class N { v: i32 }\nclass I { cb: (N) -> i32 }\nclass O { i: I }\nfun main(): i32 {\n    val o = O(I({ r -> r.v }))\n    val n = N(1)\n    return o.i.cb(n)\n}\n",
            ),
        ];
        for &(name, src) in non_pure_cases {
            let r = super::check(src);
            assert!(
                r.diagnostics.iter().any(|d| d.message.contains("#562")),
                "{name}: expected conservative #562 diagnostic, got: {:?}",
                r.diagnostics
            );
        }
    }

    #[test]
    fn runtime_p0_4_arg_side_effect_order_and_return_fnonce_inplace_ref() {
        let src = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun make_once(v: i32): FnOnce() -> i32 {
    val n: Ref<Node> = Node(v)
    return move { -> take(move n) }
}
class H { cb: (i32, i32) -> i32 }
fun main(): i32 {
    var log = 0
    val h = H({ a, b -> a * 10 + b })
    val f1: FnMut() -> i32 = { ->
        log = log * 10 + 1
        h.cb = { a, b -> 99 }
        2
    }
    val f2: FnMut() -> i32 = { ->
        log = log * 10 + 2
        3
    }
    val res = h.cb(f1(), f2())
    val g = make_once(7)
    // res=23, log=12, g()=7 -> 42
    return res + log + g()
}
"#;
        run_all_modes("p0_4_side_effects_and_fnonce_ret", src, 42);
    }
}


// ============================================================================
// 8. D-M3-4: 9 original `type found late` double-read cases as negative tests
// ============================================================================

#[test]
fn d_m3_4_original_type_found_late_double_read_cases_rejected_with_move_reason() {
    // Original `type found late | handed on`: `val g: FnOnce() -> i32 = p` followed by `plainOnce(p)`
    let head = r#"
class Cell<T> { value: T }
fun once<F: FnOnce() -> i32>(h: F): i32 { return h() }
fun plainOnce(h: FnOnce() -> i32): i32 { return h() }
fun use_it(h: (FnOnce() -> i32) -> i32): i32 { return h({ -> 6 }) }
"#;
    let late_handed = format!(
        "{head}fun main(): i32 {{\n    val c0 = Cell({{ p ->\n        val g: FnOnce() -> i32 = p\n        plainOnce(p)\n    }})\n    return use_it(c0.value)\n}}\n"
    );
    check_err("d_m3_4_type_found_late_handed_on", &late_handed, "already moved");

    // Original 8 `type found late, alias | <once use>` cases: `val g: FnOnce() -> i32 = p; val h = p; <use(h)>`
    let once_uses: &[(&str, &str)] = &[
        ("once", "h()"),
        ("either_branch", "if (true) { h() } else { h() }"),
        ("closure_fnonce_bound", "once({ -> h() })"),
        ("closure_fnonce_param", "plainOnce({ -> h() })"),
        ("closure_by_name_once", "val c = { -> h() }\n        c()"),
        ("closure_by_name_fnonce_bound", "val c = { -> h() }\n        once({ -> c() })"),
        ("handed_on", "plainOnce(h)"),
        ("beside_a_write", "var w = 0\n        val r = once({ ->\n            w = w + 5\n            h()\n        })\n        w * 10 + r"),
    ];
    for &(name, body) in once_uses {
        let src = format!(
            "{head}fun main(): i32 {{\n    val c0 = Cell({{ p ->\n        val g: FnOnce() -> i32 = p\n        val h = p\n        {body}\n    }})\n    return use_it(c0.value)\n}}\n"
        );
        check_err(&format!("d_m3_4_type_found_late_alias_{name}"), &src, "already moved");
    }
}

// ============================================================================
// 9. PR #561 rework regression tests (P1-5 CaptureMode & P1-6 affinity audit)
// ============================================================================

#[test]
fn p1_5_late_fnmut_capture_mode_updates_when_closure_kind_stays_same() {
    // NOTE: Direct call of an inferred `p` is intentionally rejected by #556 (D-M3-2 stays active until M6);
    // the exact `CaptureMode` update when `ClosureKind` stays unchanged is tested directly on
    // `propagate_late_closure_summaries` in `typeck::tests::closures::p1_5_*` (alongside DAG cycle detection).
    let src = r#"
class Cell<T> { value: T }
fun plainOnce(h: FnOnce() -> i32): i32 { return h() }
fun use_it(h: (FnOnce() -> i32) -> i32): i32 { return h({ -> 6 }) }
fun main(): i32 {
    val c0 = Cell({ p ->
        val c: FnOnce() -> i32 = { -> plainOnce(p) }
        c()
    })
    return use_it(c0.value)
}
"#;
    let res = check(src);
    assert!(res.is_ok(), "p1_5_late_fnonce_mode check failed: {:?}", res.diagnostics);
}

#[test]
fn p1_6_reinit_fnonce_var_after_move_and_branch_reinit_rules() {
    // Audited P1-6: Bork's `sema` treats `move` on a lexical `var` as permanent (`src/sema/walk.rs:254-258`);
    // `mono::affinity` matches `sema` and does NOT clear `moved_in` on `Assign`.
    let straight_reinit_rejected = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun reinit<T>(var x: T, y: T, run: (T) -> i32): i32 {
    val a = run(move x)
    x = move y
    val b = run(move x)
    return a + b
}
fun main(): i32 {
    val f1: FnOnce() -> i32 = { -> 1 }
    val f2: FnOnce() -> i32 = { -> 2 }
    return reinit(move f1, move f2, { g -> invoke(g) })
}
"#;
    check_err("p1_6_reinit_after_move", straight_reinit_rejected, "after move");

    let bad_single_arm_reinit = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun reinit_one_arm<T>(var x: T, y: T, c: bool, run: (T) -> i32): i32 {
    val a = run(move x)
    if (c) {
        x = move y
    }
    val b = run(move x)
    return a + b
}
fun main(): i32 {
    val f1: FnOnce() -> i32 = { -> 1 }
    val f2: FnOnce() -> i32 = { -> 2 }
    return reinit_one_arm(move f1, move f2, true, { g -> invoke(g) })
}
"#;
    check_err("p1_6_reinit_one_arm_still_rejected", bad_single_arm_reinit, "after move");
}

#[test]
fn p1_6_for_iter_diverging_and_presence_match_tail_binding() {
    // Exercises `PresenceMatch` multi-binding `if val (f = a, k = b)` over `Ref<Node>` where `tail`
    // is evaluated with `head` in scope (matching `sema/walk/branches.rs:58`).
    let ok_presence = r#"
class Node { id: i32 }
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun take_once<T>(x: T, run: (T) -> i32): i32 {
    val a: Ref<Node> = Node(1)
    val b: Ref<Node> = Node(2)
    return if val (n1 = a, n2 = b) {
        run(x) + n1.id + n2.id
    } else {
        0
    }
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 5 }
    return take_once(move f, { g -> invoke(g) })
}
"#;
    check_and_verify_mir("p1_6_presence_match_multi_binding", ok_presence);
}

// ============================================================================
// 10. CodeRabbit rework regression tests (Items 4, 5, 6, 7, 9, 11)
// ============================================================================

#[test]
fn cr_borrow_index_subexpr_fnonce_rejected_and_single_ok() {
    let bad = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun pick<T>(v: &Vec<String>, x: T, run: (T) -> i32): i32 {
    val item = &v[run(x)]
    return run(x) + item.length
}
fun main(): i32 {
    var v = Vec::<String>()
    v.push("hello")
    val f: FnOnce() -> i32 = { -> 0 }
    return pick(&v, move f, { g -> invoke(g) })
}
"#;
    check_err("cr_borrow_index_double_fnonce", bad, "after move");

    let ok = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun pick<T>(v: &SegVec<String>, x: T, run: (T) -> i32): i32 {
    val item = &v[run(x)]
    return item.length
}
fun main(): i32 {
    var v = SegVec::<String>()
    v.push("hello")
    val f: FnOnce() -> i32 = { -> 0 }
    return pick(&v, move f, { g -> invoke(g) })
}
"#;
    // Pre-existing limitation (also on 0f497d2 for plain `Fn` closures): `mir::lease` marks `&v` dead
    // across `CallClosure` inside `&v[run(x)]`. Verify typeck + sema + mono::affinity accept single use.
    let mut res = check(ok);
    assert!(res.is_ok(), "cr_borrow_index_single_fnonce check failed: {:?}", res.diagnostics);
    let hir = res.hir.take().expect("hir");
    let report = res.report.take().expect("report");
    bork::mono::monomorphize(&hir, &mut res.tcx, &report)
        .unwrap_or_else(|e| panic!("cr_borrow_index_single_fnonce mono failed: {e:?}"));
}

#[test]
fn cr_move_block_fresh_inner_fnonce_binding() {
    let ok = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_once<T>(f: T, run: (T) -> i32): i32 {
    var out = 0
    move (f) {
        out = run(f)
    }
    return out
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 9 }
    return run_once(move f, { g -> invoke(g) })
}
"#;
    check_and_verify_mir("cr_move_block_single_use_ok", ok);

    let bad_inner_twice = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_twice<T>(f: T, run: (T) -> i32): i32 {
    var out = 0
    move (f) {
        out = run(f) + run(f)
    }
    return out
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 9 }
    return run_twice(move f, { g -> invoke(g) })
}
"#;
    check_err("cr_move_block_inner_twice", bad_inner_twice, "after move");

    let bad_outer_after = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_outer<T>(f: T, run: (T) -> i32): i32 {
    var out = 0
    move (f) {
        out = run(f)
    }
    return out + run(f)
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 9 }
    return run_outer(move f, { g -> invoke(g) })
}
"#;
    check_err("cr_move_block_outer_after", bad_outer_after, "after move");
}

#[test]
fn cr_loop_move_ban_tracks_binding_identity_not_name() {
    let ok_for_shadow = r#"
fun main(): i32 {
    val f = 0
    var acc = 0
    for (i in 0..2) {
        val f: FnOnce() -> i32 = { -> 1 }
        acc = acc + f()
    }
    return f + acc
}
"#;
    check_and_verify_mir("cr_loop_for_shadow_fnonce", ok_for_shadow);

    let ok_while_shadow = r#"
fun main(): i32 {
    val f = 0
    var i = 0
    var acc = 0
    while (i < 2) {
        val f: FnOnce() -> i32 = { -> 1 }
        acc = acc + f()
        i = i + 1
    }
    return f + acc
}
"#;
    check_and_verify_mir("cr_loop_while_shadow_fnonce", ok_while_shadow);

    let bad_outer_still_banned = r#"
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 1 }
    var acc = 0
    for (i in 0..2) {
        acc = acc + f()
    }
    return acc
}
"#;
    check_err("cr_loop_outer_still_banned", bad_outer_still_banned, "loop");
}

#[test]
fn cr_hover_preserved_for_implicit_fnonce_and_poisoned_local_call() {
    // 1. Implicit FnOnce call site `f()` must remain observable in `observations`.
    let src_fnonce = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/build/closures/fnonce_moves_object.bork"),
    )
    .expect("read fnonce_moves_object.bork");
    let r = check(&src_fnonce);
    assert!(r.is_ok(), "{:?}", r.diagnostics);
    let report = r.report.unwrap();
    let once_node = report.roots.iter().find(|n| n.label == "fun once").unwrap();
    assert!(
        once_node.observations.iter().any(|o| o.name == "f" && matches!(o.ownership, bork::sema::Ownership::Moved { .. })),
        "implicit FnOnce call site in `fun once` must record a Moved observation for hover: {:?}",
        once_node.observations
    );

    // 2. Poisoned call of a local non-callable `f(1)` must preserve observation on `f`.
    let src_poison = r#"
fun main(): i32 {
    val f = 1
    return f(1)
}
"#;
    let r = check(src_poison);
    assert!(!r.is_ok());
    let report = r.report.unwrap();
    let main_node = report.roots.iter().find(|n| n.label == "fun main").unwrap();
    assert!(
        main_node.observations.iter().any(|o| o.name == "f"),
        "poisoned local call must keep hover observation for `f`: {:?}",
        main_node.observations
    );
}

#[test]
fn p0_2_implicit_move_block_fresh_inner_fnonce_binding() {
    // 1. Generic T specialized to FnOnce with implicit `move { ... }`: single inner use allowed.
    let ok_generic = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_once<T>(f: T, run: (T) -> i32): i32 {
    var out = 0
    move {
        out = run(f)
    }
    return out
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 9 }
    return run_once(move f, { g -> invoke(g) })
}
"#;
    check_and_verify_mir("p0_2_implicit_generic_single_ok", ok_generic);

    // 2. Concrete FnOnce with implicit `move { ... }`: single inner use allowed.
    let ok_concrete = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 9 }
    var out = 0
    move {
        out = invoke(f)
    }
    return out
}
"#;
    check_and_verify_mir("p0_2_implicit_concrete_single_ok", ok_concrete);

    // 3. Implicit `move { ... }` double inner use rejected (generic & concrete).
    let bad_inner_generic = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_twice<T>(f: T, r1: (T) -> i32, r2: (T) -> i32): i32 {
    var out = 0
    move {
        out = r1(f) + r2(f)
    }
    return out
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 9 }
    return run_twice(move f, { g -> invoke(g) }, { g -> invoke(g) })
}
"#;
    check_err("p0_2_implicit_generic_inner_twice", bad_inner_generic, "`f` after move");

    let bad_inner_concrete = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 9 }
    var out = 0
    move {
        out = invoke(f) + invoke(f)
    }
    return out
}
"#;
    check_err("p0_2_implicit_concrete_inner_twice", bad_inner_concrete, "`f`");

    // 4. Outer use after implicit `move { ... }` rejected (generic & concrete).
    let bad_outer_generic = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_outer<T>(f: T, r1: (T) -> i32, r2: (T) -> i32): i32 {
    var out = 0
    move {
        out = r1(f)
    }
    return out + r2(f)
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 9 }
    return run_outer(move f, { g -> invoke(g) }, { g -> invoke(g) })
}
"#;
    check_err("p0_2_implicit_generic_outer_after", bad_outer_generic, "`f` after move");

    let bad_outer_concrete = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 9 }
    var out = 0
    move {
        out = invoke(f)
    }
    return out + invoke(f)
}
"#;
    check_err("p0_2_implicit_concrete_outer_after", bad_outer_concrete, "`f`");

    // 5. Nested implicit/explicit `move` blocks.
    let ok_nested = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_nested<T>(f: T, run: (T) -> i32): i32 {
    var out = 0
    move {
        move {
            out = run(f)
        }
    }
    return out
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 9 }
    return run_nested(move f, { g -> invoke(g) })
}
"#;
    check_and_verify_mir("p0_2_implicit_nested_ok", ok_nested);

    let bad_nested_after_inner = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_nested<T>(f: T, r1: (T) -> i32, r2: (T) -> i32): i32 {
    var out = 0
    move {
        move {
            out = r1(f)
        }
        out = out + r2(f)
    }
    return out
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 9 }
    return run_nested(move f, { g -> invoke(g) }, { g -> invoke(g) })
}
"#;
    check_err("p0_2_implicit_nested_outer_after_inner", bad_nested_after_inner, "`f` after move");

    // 6. Shadowing inside implicit `move` block must NOT consume outer `f`.
    let ok_shadow = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_shadow<T>(f: T, g: T, r1: (T) -> i32, r2: (T) -> i32): i32 {
    var out = 0
    move {
        val f = g
        out = r1(f)
    }
    return out + r2(f)
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 1 }
    val g: FnOnce() -> i32 = { -> 2 }
    return run_shadow(move f, move g, { h -> invoke(h) }, { h -> invoke(h) })
}
"#;
    check_and_verify_mir("p0_2_implicit_shadow_outer_preserved", ok_shadow);

    // 7. Loop & branch + return/break/continue on allowed paths.
    let ok_loop_branch = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_cf<T>(f: T, cond: bool, run: (T) -> i32): i32 {
    var acc = 0
    for (i in 0..2) {
        if (i == 0) { continue }
        val inner: FnOnce() -> i32 = { -> 3 }
        move {
            acc = acc + inner()
        }
    }
    move {
        if (cond) {
            return run(f)
        }
        return acc
    }
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 7 }
    return run_cf(move f, true, { g -> invoke(g) })
}
"#;
    check_and_verify_mir("p0_2_implicit_cf_return_continue_ok", ok_loop_branch);

    // 8. Diverging branch inside implicit `move { ... }`: outer `f` is STILL consumed at MoveBlock entry!
    let bad_div_branch = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_div<T>(f: T, cond: bool, r1: (T) -> i32, r2: (T) -> i32): i32 {
    move {
        if (cond) {
            return r1(f)
        }
    }
    return r2(f)
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 7 }
    return run_div(move f, false, { g -> invoke(g) }, { g -> invoke(g) })
}
"#;
    check_err("p0_2_implicit_diverging_branch_still_consumes_outer", bad_div_branch, "`f` after move");
}

#[test]
fn cr_duplicate_move_of_copy_scalar_lowers_to_copy_and_passes_mir() {
    let src = r#"
fun pair(a: i32, b: i32): i32 { return a + b }
fun main(): i32 {
    val n = 21
    return pair(move n, move n)
}
"#;
    check_and_verify_mir("cr_pair_move_scalar", src);
}

#[test]
fn p0_1_copy_scalar_move_matrix_and_runtime() {
    // 1. Check + MIR verify across Copy scalar types, `val a = move n; val b = n`, generic T=i32,
    //    direct call & CallClosure, closure capture, conditional & loop.
    let src_matrix = r#"
fun pair_i32(a: i32, b: i32): i32 { return a + b }
fun pair_i64(a: i64, b: i64): i64 { return a + b }
fun pair_f64(a: f64, b: f64): f64 { return a + b }
fun pair_bool(a: bool, b: bool): i32 { return if (a && b) { 1 } else { 0 } }
fun pair_gen<T>(a: T, b: T, add: (T, T) -> i32): i32 { return add(move a, move b) }
fun main(): i32 {
    val n: i32 = 5
    val a = move n
    val b = n
    val s1 = pair_i32(move n, move n) + a + b
    val m: i64 = 3
    val s2 = pair_i64(move m, move m)
    val f: f64 = 1.5
    val s3 = pair_f64(move f, move f)
    val flag = true
    val s4 = pair_bool(move flag, move flag)
    val cb: (i32, i32) -> i32 = { x, y -> x + y }
    val s5 = cb(move n, move n)
    val s6 = pair_gen(2, 3, { x, y -> x + y })
    val cap = move { -> (move n) + (move n) }
    var acc = 0
    for (i in 0..2) {
        if (i == 0) {
            acc = acc + pair_i32(move n, move n)
        } else {
            acc = acc + cap()
        }
    }
    if (s2 > 0 && s3 > 0.0) {
        return s1 + s4 + s5 + s6 + acc
    }
    return 0
}
"#;
    check_and_verify_mir("p0_1_copy_matrix", src_matrix);

    // Runtime exit verification: 20 + 1 + 10 + 5 + 20 = 56
    #[cfg(feature = "codegen")]
    {
        let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("m3_p0_1_copy_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("main.bork");
        std::fs::write(&input, src_matrix).unwrap();
        let bin = dir.join("bin");
        let bout = std::process::Command::new(env!("CARGO_BIN_EXE_bork"))
            .args(["build", "-o", bin.to_str().unwrap(), input.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(bout.status.code(), Some(0), "build failed:\n{}", String::from_utf8_lossy(&bout.stderr));
        let rout = std::process::Command::new(&bin).output().unwrap();
        assert_eq!(rout.status.code(), Some(56), "wrong exit code for p0_1_copy_matrix");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 2. Negative tests: non-Copy String and FnOnce MUST still reject double move.
    let bad_str = r#"
fun pair_s(a: String, b: String): i32 { return a.length + b.length }
fun main(): i32 {
    val s = "hi"
    return pair_s(move s, move s)
}
"#;
    check_err("p0_1_neg_string_double_move", bad_str, "already moved");

    let bad_fnonce = r#"
fun pair_f(a: FnOnce() -> i32, b: FnOnce() -> i32): i32 { return a() + b() }
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 1 }
    return pair_f(move f, move f)
}
"#;
    check_err("p0_1_neg_fnonce_double_move", bad_fnonce, "already moved");
}

#[test]
fn p0_3_implicit_move_block_differential_matrix() {
    // End-to-end differential tests covering F: FnOnce, unconstrained T, conditional/unexecuted branch,
    // return path, break/continue, short-circuit, nested explicit/implicit, shadowing, and closures.
    let ok_bound = r#"
fun call_once<F: FnOnce() -> i32>(f: F, cond: bool): i32 {
    move {
        if (cond) { return f() }
        return 0
    }
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 7 }
    return call_once(move f, true)
}
"#;
    check_and_verify_mir("p0_3_fnonce_bound_implicit_move", ok_bound);

    let bad_bound_outer = r#"
fun call_once<F: FnOnce() -> i32>(f: F, cond: bool): i32 {
    move {
        if (cond) { return f() }
    }
    return f()
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 7 }
    return call_once(move f, false)
}
"#;
    check_err("p0_3_fnonce_bound_outer_after_div", bad_bound_outer, "`f`: already moved");

    let ok_unexecuted_branch = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_u<T>(f: T, r1: (T) -> i32): i32 {
    var out = 0
    move {
        if (false) { out = r1(f) }
    }
    return out
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 3 }
    return run_u(move f, { g -> invoke(g) })
}
"#;
    check_and_verify_mir("p0_3_unexecuted_branch_ok", ok_unexecuted_branch);

    let bad_unexecuted_branch_outer = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_u<T>(f: T, r1: (T) -> i32, r2: (T) -> i32): i32 {
    var out = 0
    move {
        if (false) { out = r1(f) }
    }
    return out + r2(f)
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 3 }
    return run_u(move f, { g -> invoke(g) }, { g -> invoke(g) })
}
"#;
    check_err("p0_3_unexecuted_branch_outer_rejected", bad_unexecuted_branch_outer, "`f` after move");

    let ok_short_circuit = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_sc<T>(f: T, flag: bool, r1: (T) -> i32): i32 {
    move {
        if (flag && r1(f) > 0) { return 1 }
        return 0
    }
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 3 }
    return run_sc(move f, true, { g -> invoke(g) })
}
"#;
    check_and_verify_mir("p0_3_short_circuit_ok", ok_short_circuit);

    let ok_mixed_nested = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_mix<T>(f: T, run: (T) -> i32): i32 {
    var out = 0
    move {
        move (f) {
            out = run(f)
        }
    }
    return out
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 5 }
    return run_mix(move f, { g -> invoke(g) })
}
"#;
    check_and_verify_mir("p0_3_mixed_implicit_explicit_ok", ok_mixed_nested);

    let bad_closure_inside_implicit = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_clo<T>(f: T, run: (T) -> i32): i32 {
    var out = 0
    move {
        val c = move { -> run(f) }
        out = c()
    }
    return out
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 8 }
    return run_clo(move f, { g -> invoke(g) })
}
"#;
    check_err("p0_3_closure_inside_implicit_fn_rejected", bad_closure_inside_implicit, "cannot capture `FnOnce`");

    let ok_closure_inside_implicit = r#"
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun run_clo<T>(f: T, run: (T) -> i32): i32 {
    var out = 0
    move {
        val c = { -> run(f) }
        out = c()
    }
    return out
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 8 }
    return run_clo(move f, { g -> invoke(g) })
}
"#;
    // Plain closure reading `T = FnOnce` as a value is also conservatively rejected as `Fn`.
    check_err("p0_3_plain_closure_inside_implicit_fn_rejected", ok_closure_inside_implicit, "cannot capture `FnOnce`");
}

#[test]
fn p0_move_closure_implicit_move_block_matrix_and_runtime() {
    // 1. Implicit `move` closure with implicit `MoveBlock` over generic `T` (dormant & called).
    let ok_dormant_t = r#"
fun id<T>(x: T): T { return x }
fun helper<T>(x: T): i32 {
    val c = move { ->
        var r = 0
        move {
            val _ = id(x)
            r = 11
        }
        r
    }
    return 11
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 42 }
    return helper(move f)
}
"#;
    check_and_verify_mir("p0_mv_clo_dormant_t", ok_dormant_t);

    // 2. Explicit `move (x)` closure with implicit `MoveBlock` over generic `T` (single use ok, runtime check).
    let ok_explicit_t = r#"
fun id<T>(x: T): T { return x }
fun helper<T>(x: T, run: (T) -> i32): i32 {
    val c = move (x, run) { ->
        var out = 0
        move {
            out = run(id(x))
        }
        out
    }
    return c()
}
fun invoke(g: FnOnce() -> i32): i32 { return g() }
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 29 }
    return helper(move f, { g -> invoke(g) })
}
"#;
    // Explicit `move (x, run)` closure over generic `T = FnOnce`: `bork check` accepts, `mono` enforces `FnOnce` capture contract.
    check_and_verify_mir("p0_mv_clo_explicit_t_ok", ok_explicit_t);

    // 3. `move` closure with explicit `move (x)` capturing generic `T` used twice inside implicit `MoveBlock` -> rejected.
    let bad_explicit_twice = r#"
fun id<T>(x: T): T { return x }
fun helper<T>(x: T): i32 {
    val c = move (x) { ->
        move {
            val _ = id(x)
            val _2 = id(x)
        }
        1
    }
    return 1
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 42 }
    return helper(move f)
}
"#;
    check_err("p0_mv_clo_explicit_inner_twice", bad_explicit_twice, "after move");

    // 4. `move` closure with implicit captures using `x` after implicit `MoveBlock` -> rejected.
    let bad_implicit_outer = r#"
fun id<T>(x: T): T { return x }
fun helper<T>(x: T): i32 {
    val c = move { ->
        move {
            val _ = id(x)
        }
        val _2 = id(x)
        1
    }
    return 1
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 42 }
    return helper(move f)
}
"#;
    check_err("p0_mv_clo_implicit_outer_after", bad_implicit_outer, "after move");

    // 5. `F: FnOnce` parameter inside `move` closure with implicit `MoveBlock` (single use ok, double rejected).
    let ok_bound = r#"
fun helper<F: FnOnce() -> i32>(x: F): i32 {
    val c = move { ->
        var r = 0
        move {
            r = x()
        }
        r
    }
    return c()
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 33 }
    return helper(move f)
}
"#;
    check_and_verify_mir("p0_mv_clo_fnonce_bound_ok", ok_bound);

    // 6. Captureless `move` closure with local `FnOnce` and implicit `MoveBlock` (single ok + runtime + double rejected + outer after rejected).
    let ok_nocap = r#"
fun run_local(): i32 {
    val c = move { ->
        val f: FnOnce() -> i32 = { -> 23 }
        var out = 0
        move {
            out = f()
        }
        out
    }
    return c()
}
fun main(): i32 {
    return run_local()
}
"#;
    check_and_verify_mir("p0_mv_clo_nocap_local_ok", ok_nocap);

    let bad_nocap_twice = r#"
fun main(): i32 {
    val c = move { ->
        val f: FnOnce() -> i32 = { -> 23 }
        var out = 0
        move {
            out = f() + f()
        }
        out
    }
    return c()
}
"#;
    check_err("p0_mv_clo_nocap_inner_twice", bad_nocap_twice, "`f`");

    let bad_nocap_outer = r#"
fun main(): i32 {
    val c = move { ->
        val f: FnOnce() -> i32 = { -> 23 }
        var out = 0
        move {
            out = f()
        }
        out + f()
    }
    return c()
}
"#;
    check_err("p0_mv_clo_nocap_outer_after", bad_nocap_outer, "`f`");

    // 7. Shadowing of capture/param/local + nested plain & move closures + explicit `move x` inside `move` closure.
    let ok_shadow_and_nested = r#"
fun id<T>(x: T): T { return x }
fun helper<T>(x: T, y: T): i32 {
    val c = move { ->
        val inner: (T) -> i32 = { p ->
            var v = 0
            move {
                val _ = id(p)
                v = 1
            }
            v
        }
        move {
            val x = y
            val _ = id(x)
        }
        val _ = id(x)
        val _2 = inner
        1
    }
    return 1
}
fun main(): i32 {
    val a: FnOnce() -> i32 = { -> 1 }
    val b: FnOnce() -> i32 = { -> 2 }
    return helper(move a, move b)
}
"#;
    check_and_verify_mir("p0_mv_clo_shadow_and_nested_ok", ok_shadow_and_nested);

    let ok_explicit_move_inside = r#"
fun id<T>(x: T): T { return x }
fun helper<T>(x: T): i32 {
    val c = move { ->
        move {
            val _ = id(move x)
        }
        1
    }
    return 1
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 42 }
    return helper(move f)
}
"#;
    check_and_verify_mir("p0_mv_clo_explicit_move_inside_ok", ok_explicit_move_inside);

    let bad_explicit_move_then_use = r#"
fun id<T>(x: T): T { return x }
fun helper<T>(x: T): i32 {
    val c = move { ->
        move {
            if (false) {
                val _ = id(move x)
            }
        }
        val _2 = id(x)
        1
    }
    return 1
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 42 }
    return helper(move f)
}
"#;
    check_err("p0_mv_clo_explicit_move_then_use", bad_explicit_move_then_use, "after move");

    // 8. Runtime execution of concrete + captureless + F:FnOnce + generic-instantiated move closures with implicit MoveBlock.
    #[cfg(feature = "codegen")]
    {
        let rt_src = r#"
fun id<T>(x: T): T { return x }
fun gen_dormant<T>(x: T): i32 {
    val c = move { ->
        move {
            val _ = id(x)
        }
        7
    }
    return 19
}
fun bound_call<F: FnOnce() -> i32>(x: F): i32 {
    val c = move { ->
        var r = 0
        move {
            r = x()
        }
        r
    }
    return c()
}
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 1 }
    val a = gen_dormant(move f)
    val f2: FnOnce() -> i32 = { -> 10 }
    val b = bound_call(move f2)
    val c = move { ->
        val g: FnOnce() -> i32 = { -> 13 }
        var out = 0
        move {
            out = g()
        }
        out
    }
    return a + b + c()
}
"#;
        let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("m3_p0_mv_clo_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("main.bork");
        std::fs::write(&input, rt_src).unwrap();
        let bin = dir.join("bin");
        let bout = std::process::Command::new(env!("CARGO_BIN_EXE_bork"))
            .args(["build", "-o", bin.to_str().unwrap(), input.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(bout.status.code(), Some(0), "build failed:\n{}", String::from_utf8_lossy(&bout.stderr));
        let rout = std::process::Command::new(&bin).output().unwrap();
        assert_eq!(rout.status.code(), Some(42), "wrong exit code for p0_move_closure runtime");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn issue_557_copy_move_direct_and_closure_exit_14() {
    let direct = r#"
fun g(a: i32): i32 { return a }
fun main(): i32 {
    var x: i32 = 7
    val n = g(move x)
    return n + x
}
"#;
    let closure = r#"
fun go(f: (i32) -> i32): i32 {
    var x: i32 = 7
    val n = f(move x)
    return n + x
}
fun main(): i32 { return go({ a -> a }) }
"#;
    check_and_verify_mir("issue_557_direct", direct);
    check_and_verify_mir("issue_557_closure", closure);

    #[cfg(feature = "codegen")]
    {
        for (name, src) in [("direct", direct), ("closure", closure)] {
            let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
                .join(format!("m3_issue_557_{name}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let input = dir.join("main.bork");
            std::fs::write(&input, src).unwrap();
            let bin = dir.join("bin");
            let bout = std::process::Command::new(env!("CARGO_BIN_EXE_bork"))
                .args(["build", "-o", bin.to_str().unwrap(), input.to_str().unwrap()])
                .output()
                .unwrap();
            assert_eq!(bout.status.code(), Some(0), "issue_557_{name} build failed:\n{}", String::from_utf8_lossy(&bout.stderr));
            let rout = std::process::Command::new(&bin).output().unwrap();
            assert_eq!(rout.status.code(), Some(14), "issue_557_{name} wrong exit code");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    // Real moves of non-Copy types (`String`, `Ref<T>`, `FnOnce`) must remain rejected.
    check_err(
        "issue_557_neg_ref",
        "class Node { id: i32 }\nfun g(a: Ref<Node>): i32 { return if val n = a { n.id } else { 0 } }\nfun main(): i32 {\n    var x: Ref<Node> = Node(3)\n    val n = g(move x)\n    return n + g(x)\n}\n",
        "after move",
    );
    check_err(
        "issue_557_neg_string",
        "fun g(a: String): i32 { return a.length }\nfun main(): i32 {\n    var x: String = \"abc\"\n    val n = g(move x)\n    return n + x.length\n}\n",
        "after move",
    );
    check_err(
        "issue_557_neg_fnonce",
        "fun g(a: FnOnce() -> i32): i32 { return a() }\nfun main(): i32 {\n    var x: FnOnce() -> i32 = { -> 3 }\n    val n = g(move x)\n    return n + x()\n}\n",
        "already moved",
    );
}
