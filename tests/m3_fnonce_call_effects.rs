//! M3 / #555 A regression, differential, and qualification tests:
//! - Named `FnOnce` consumption (locals, params, `F: FnOnce`, aliases, branches, loops,
//!   `while` conditions, short-circuit `&&`/`||`/`?:`, coercions, nested captures, generics).
//! - `CallClosure` argument ownership parity with direct calls across all 12 type categories.
//! - Late-inference `Fn -> FnOnce` propagation and fail-closed bound checks.
//! - D-M3-1 fixes: multi-level local aliases (`repro6b`), `Ref<T>`/`AdapRef` parity (`repro7b`),
//!   callee-before-args evaluation order (`repro10`).
//! - D-M3-2: `#556` temporary shortcuts remain active until M6.

use bork::frontend::check;
use bork::mir::build::build_function_results;
use bork::mir::safepoint::verify_executable_with;
use bork::mir::Summaries;

#[cfg(feature = "codegen")]
mod common;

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

/// Checks frontend, monomorphizes, builds executable MIR, and verifies every MIR body.
fn check_and_verify_mir(name: &str, src: &str) {
    let mut res = check(src);
    assert!(res.is_ok(), "{name}: check failed: {:?}", res.diagnostics);
    let hir = res.hir.take().expect("hir");
    let report = res.report.take().expect("report");
    let mono = bork::mono::monomorphize(&hir, &mut res.tcx, &report)
        .unwrap_or_else(|e| panic!("{name}: mono failed: {e:?}"));
    let bodies: Vec<_> = build_function_results(&mono, &res.tcx)
        .unwrap_or_else(|e| panic!("{name}: mir build setup failed: {e:?}"))
        .into_iter()
        .map(|r| r.unwrap_or_else(|e| panic!("{name}: mir build failed: {e:?}")))
        .collect();
    let sums = Summaries::of(bodies.iter(), &res.tcx);
    for b in &bodies {
        let errs = verify_executable_with(b, &res.tcx, &sums);
        assert!(errs.is_empty(), "{name}: MIR verify failed for `{}`: {errs:?}", b.name);
    }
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
// 6. D-M3-2: #556 temporary shortcuts remain active until M6
// ============================================================================

#[test]
fn d_m3_2_556_temporary_shortcuts_stay_active() {
    let inferred_local = r#"
class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun id<T>(x: T): T { return x }
fun main(): i32 {
    val n: Ref<Node> = Node(6)
    val f: FnOnce() -> i32 = move { -> take(move n) }
    val g = id(f)
    return g()
}
"#;
    check_err("556_shortcut_call_rs", inferred_local, "not supported yet");

    let bare_field = r#"
class K {
    o: FnOnce() -> i32
    fun go(): i32 { return o() }
}
fun main(): i32 {
    val k = K({ -> 6 })
    return k.go()
}
"#;
    check_err("556_shortcut_method_rs", bare_field, "not supported yet");
}

// ============================================================================
// 7. Runtime, debug-runtime, and lease audit qualification (codegen)
// ============================================================================

#[cfg(feature = "codegen")]
mod runtime_qual {
    use super::common::parse_audit_report;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    fn run_all_modes(name: &str, src: &str, want_exit: i32) {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("m3_qual_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("main.bork");
        fs::write(&input, src).unwrap();

        for (tag, debug, audit, gc_policy) in [
            ("release", false, false, None),
            ("debug_audit_off", true, true, Some("off")),
            ("debug_audit_tracing", true, true, Some("tracing")),
            ("debug_audit_rc", true, true, Some("rc")),
            ("debug_audit_rc_hybrid", true, true, Some("rc-hybrid")),
        ] {
            let bin = dir.join(format!("bin_{tag}"));
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_bork"));
            cmd.arg("build").arg("-o").arg(&bin);
            if debug {
                cmd.arg("-g");
            }
            let out = cmd.arg(&input).output().unwrap();
            assert_eq!(
                out.status.code(),
                Some(0),
                "{name} ({tag}) build failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );

            let mut run = Command::new(&bin);
            run.env_remove("BORK_LEASE_AUDIT").env_remove("BORK_ADAPTIVE_GC");
            if audit {
                run.env("BORK_LEASE_AUDIT", "1");
            }
            if let Some(p) = gc_policy {
                run.env("BORK_ADAPTIVE_GC", p);
            }
            let res = run.output().unwrap();
            assert_eq!(
                res.status.code(),
                Some(want_exit),
                "{name} ({tag}) exit mismatch:\nstderr: {}",
                String::from_utf8_lossy(&res.stderr)
            );
            if audit {
                let stderr = String::from_utf8_lossy(&res.stderr);
                let report = parse_audit_report(&stderr)
                    .unwrap_or_else(|e| panic!("{name} ({tag}) lease audit failed: {e}\n{stderr}"));
                assert_eq!(report["outstanding"], 0, "{name} ({tag}) leaked leases: {report:?}");
            }
        }
    }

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
