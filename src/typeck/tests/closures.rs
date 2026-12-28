use crate::diag::Phase;

use super::{diags_of, hir_of};

#[test]
fn trailing_closure_arg_count() {
    let src = r#"
fun action(a: i32, b: i32, block: (i32, i32) -> i32): i32 {
    return block(a, b)
}
fun main(): i32 {
    return action(1, 2) { x -> x }
}
"#;
    assert!(diags_of(src).iter().any(|d| d.phase == Phase::Type));
}

#[test]
fn closure_expression_takes_its_signature_from_the_annotation() {
    let src = r#"
fun main(): i32 {
    val f: (i32) -> i32 = { x -> x + 1 }
    return f(2)
}
"#;
    hir_of(src);
}

#[test]
fn closure_expression_passes_where_a_function_is_expected() {
    let src = r#"
fun twice(f: (i32) -> i32, v: i32): i32 {
    return f(f(v))
}
fun main(): i32 {
    return twice({ x -> x * 2 }, 3)
}
"#;
    hir_of(src);
}

#[test]
fn closure_expression_body_must_match_the_expected_result() {
    let src = r#"
fun main() {
    val f: (i32) -> i32 = { x -> true }
}
"#;
    assert!(diags_of(src).iter().any(|d| d.phase == Phase::Type));
}

#[test]
fn closure_expression_arity_must_match_the_expected_function() {
    let src = r#"
fun main() {
    val f: (i32, i32) -> i32 = { x -> x }
}
"#;
    assert!(diags_of(src).iter().any(|d| d.phase == Phase::Type));
}

#[test]
fn fn_bound_lets_a_generic_function_call_its_parameter() {
    let src = r#"
fun apply<F: Fn(i32) -> i32>(f: F, v: i32): i32 {
    return f(v)
}
fun main(): i32 {
    return apply({ x -> x + 1 }, 2)
}
"#;
    hir_of(src);
}

#[test]
fn fn_bound_accepts_a_function_typed_argument() {
    let src = r#"
fun apply<F: Fn(i32) -> i32>(f: F, v: i32): i32 {
    return f(v)
}
fun twice(g: (i32) -> i32): i32 {
    return apply(g, 1)
}
"#;
    hir_of(src);
}

#[test]
fn fn_bound_rejects_a_closure_with_another_signature() {
    let src = r#"
fun apply<F: Fn(i32) -> i32>(f: F, v: i32): i32 {
    return f(v)
}
fun main(): i32 {
    return apply({ x -> true }, 2)
}
"#;
    assert!(diags_of(src).iter().any(|d| d.phase == Phase::Type));
}

#[test]
fn fn_bound_works_with_a_trailing_closure() {
    let src = r#"
fun apply<F: FnMut(i32) -> i32>(v: i32, f: F): i32 {
    return f(v)
}
fun main(): i32 {
    return apply(2) { x -> x * 3 }
}
"#;
    hir_of(src);
}

#[test]
fn a_trailing_closure_is_checked_as_the_calls_last_argument() {
    use crate::hir::{HirExprKind, HirStmt};
    let hir = hir_of("fun apply(v: i32, f: (i32) -> i32): i32 {\n    return f(v)\n}\nfun main(): i32 {\n    return apply(2) { x -> x + 1 }\n}");
    let main = hir.functions.iter().find(|f| f.name == "main").expect("main");
    let Some(HirStmt::Return { value: Some(call) }) = main.body.stmts.last() else { panic!("{:?}", main.body.stmts) };
    let HirExprKind::Call { args, .. } = &call.kind else { panic!("{call:?}") };
    assert_eq!(args.len(), 2);
    assert!(matches!(args[1].kind, HirExprKind::Closure { .. }), "{:?}", args[1].kind);
}

#[test]
fn a_trailing_closure_is_one_argument_too_many_for_a_call_without_a_function_parameter() {
    let src = "fun add(a: i32, b: i32): i32 {\n    return a + b\n}\nfun main(): i32 {\n    return add(1, 2) { x -> x }\n}";
    assert!(diags_of(src).iter().any(|d| d.message.contains("expects 2 arguments, got 3")), "{:?}", diags_of(src));
}

#[test]
fn a_trailing_closure_is_checked_against_the_last_parameters_type() {
    let src = "fun apply(v: i32, f: (i32) -> i32): i32 {\n    return f(v)\n}\nfun main(): i32 {\n    return apply(2) { x -> true }\n}";
    assert!(diags_of(src).iter().any(|d| d.phase == Phase::Type), "{:?}", diags_of(src));
}

#[test]
fn trailing_and_positional_closures_agree_on_kind_and_move_captures() {
    let hdr = "fun run<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun runMut<F: FnMut() -> i32>(f: F): i32 {\n    return f()\n}\nfun runOnce<F: FnOnce() -> i32>(f: F): i32 {\n    return f()\n}\n";
    let main = |body: &str| format!("{hdr}fun main(): i32 {{\n    var n = 1\n    {body}\n}}");
    // A writing closure is FnMut by either syntax, and not Fn by either.
    for call in ["return runMut({ -> n = 2\n 0 })", "return runMut() { -> n = 2\n 0 }"] {
        hir_of(&main(call));
    }
    for call in ["return run({ -> n = 2\n 0 })", "return run() { -> n = 2\n 0 }"] {
        assert!(diags_of(&main(call)).iter().any(|d| d.message.contains("FnMut")), "{call}");
    }
    // A reading closure satisfies all three, and a `move` one owns its capture.
    for call in ["return runOnce({ -> n })", "return runOnce() { -> n }", "return run(move (n) { -> n })", "return run() move (n) { -> n }"] {
        hir_of(&main(call));
    }
}

#[test]
fn closure_kind_follows_how_the_body_uses_a_capture() {
    // Reads only: satisfies Fn. Assigns: FnMut but not Fn. Moves out: FnOnce only.
    let reads = "fun apply<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    val n = 1\n    return apply({ -> n })\n}";
    hir_of(reads);
    let writes = "fun apply<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    var n = 1\n    return apply({ -> n = 2\n 0 })\n}";
    assert!(diags_of(writes).iter().any(|d| d.message.contains("FnMut")), "{:?}", diags_of(writes));
    let writes_ok = "fun apply<F: FnMut() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    var n = 1\n    return apply({ -> n = 2\n 0 })\n}";
    hir_of(writes_ok);
}

#[test]
fn closure_expression_records_its_captures() {
    use crate::hir::HirExprKind;
    let src = "fun main(): i32 {\n    val a = 1\n    val b = 2\n    val f: () -> i32 = { -> a + 1 }\n    return f()\n}";
    let hir = hir_of(src);
    let found = hir.functions[0].body.stmts.iter().find_map(|s| match s {
        crate::hir::HirStmt::VarDecl { value, name, .. } if name == "f" => Some(value),
        _ => None,
    });
    let HirExprKind::Closure { captures, .. } = &found.expect("val f").kind else { panic!("closure") };
    assert_eq!(captures.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["a"]);
}

#[test]
fn plain_closure_that_captures_is_a_view_and_cannot_be_returned() {
    let src = "fun make(): () -> i32 {\n    val n = 1\n    return { -> n }\n}";
    assert!(diags_of(src).iter().any(|d| d.message.contains("cannot return a closure that borrows")), "{:?}", diags_of(src));
}

#[test]
fn plain_closure_without_captures_may_be_returned() {
    hir_of("fun make(): () -> i32 {\n    return { -> 1 }\n}");
}

#[test]
fn a_view_closure_cannot_be_stored_in_a_var_or_assigned_to_an_outer_one() {
    let init = "fun main() {\n    val n = 1\n    var keep = { -> n }\n}";
    assert!(diags_of(init).iter().any(|d| d.message.contains("borrows its captures")));
    let assign = "fun main() {\n    var keep: () -> i32 = { -> 0 }\n    var n = 5\n    keep = { -> n }\n}";
    assert!(diags_of(assign).iter().any(|d| d.message.contains("borrows its captures")));
}

#[test]
fn closures_without_borrowed_captures_may_be_stored_in_a_var() {
    hir_of("fun main() {\n    var keep: () -> i32 = { -> 0 }\n    keep = { -> 1 }\n}");
    hir_of("fun main() {\n    val n = 3\n    var keep = move (n) { -> n }\n}");
}

#[test]
fn a_nested_closure_that_assigns_makes_the_outer_one_fn_mut() {
    let src = "fun apply<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    var n = 1\n    return apply({ -> val inner = { -> n = n + 1\n n }\n inner() })\n}";
    assert!(diags_of(src).iter().any(|d| d.message.contains("FnMut")), "{:?}", diags_of(src));
}

#[test]
fn break_inside_a_closure_does_not_reach_a_loop_outside_it() {
    let src = "fun run(f: () -> i32): i32 {\n    return f()\n}\nfun main() {\n    var i = 0\n    while (i < 3) {\n        run() { -> break\n 1 }\n        i = i + 1\n    }\n}";
    assert!(diags_of(src).iter().any(|d| d.message.contains("break")), "{:?}", diags_of(src));
}

#[test]
fn an_outer_name_used_before_a_same_named_declaration_is_still_captured() {
    use crate::hir::HirExprKind;
    let src = "fun main(): i32 {\n    val x = 3\n    val s: (i32) -> i32 = { y -> val z = x + y\n val x = 10\n x + z }\n    return s(1)\n}";
    let hir = hir_of(src);
    let value = hir.functions[0].body.stmts.iter().find_map(|s| match s {
        crate::hir::HirStmt::VarDecl { value, name, .. } if name == "s" => Some(value),
        _ => None,
    });
    let HirExprKind::Closure { captures, .. } = &value.expect("val s").kind else { panic!("closure") };
    assert_eq!(captures.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["x"]);
}

#[test]
fn a_move_capture_list_names_exactly_what_the_body_uses() {
    let unlisted = "fun main() {\n    val n = 1\n    val m = 2\n    val f = move (n) { -> n + m }\n}";
    assert!(diags_of(unlisted).iter().any(|d| d.message.contains("`m` is used by the closure but not listed")));
    let unused = "fun main() {\n    val n = 1\n    val m = 2\n    val f = move (n, m) { -> n }\n}";
    assert!(diags_of(unused).iter().any(|d| d.message.contains("`m` is listed")));
    hir_of("fun main() {\n    val n = 1\n    val m = 2\n    val f = move (n, m) { -> n + m }\n}");
}

#[test]
fn a_view_closure_stays_a_view_when_annotated_as_a_function_type() {
    let moved = "fun main() {\n    var keep: () -> i32 = { -> 0 }\n    var n = 5\n    val h: () -> i32 = { -> n }\n    keep = move h\n}";
    assert!(diags_of(moved).iter().any(|d| d.message.contains("borrows its captures")), "{:?}", diags_of(moved));
    let returned = "fun make(): () -> i32 {\n    val n = 1\n    val h: () -> i32 = { -> n }\n    return h\n}";
    assert!(diags_of(returned).iter().any(|d| d.message.contains("cannot return a closure that borrows")), "{:?}", diags_of(returned));
    hir_of("fun main() {\n    val n = 5\n    val h: () -> i32 = { -> n }\n    val g = h\n}");
}

#[test]
fn a_local_closure_parameter_shadows_a_global_function_of_the_same_name() {
    use crate::hir::{HirExprKind, UseKind};
    let src = "fun f(x: i32): i32 {\n    return x + 100\n}\nfun apply(f: (i32) -> i32): i32 {\n    return f(1)\n}";
    let hir = hir_of(src);
    let apply = hir.functions.iter().find(|f| f.name == "apply").expect("apply");
    let crate::hir::HirStmt::Return { value: Some(call) } = &apply.body.stmts[0] else { panic!("return") };
    let HirExprKind::Call { callee, .. } = &call.kind else { panic!("call") };
    assert!(matches!(&callee.kind, HirExprKind::Ident { use_kind: UseKind::Copy, .. }), "{:?}", callee.kind);
}

#[test]
fn an_unconstrained_closure_parameter_is_a_diagnostic_not_a_panic() {
    let src = "fun main() {\n    val f = { unused -> 1 }\n}";
    assert!(diags_of(src).iter().any(|d| d.message.contains("closure parameter `unused`")));
}

#[test]
fn an_fn_bound_satisfies_a_weaker_fn_mut_bound() {
    hir_of("fun run<G: FnMut() -> i32>(g: G): i32 {\n    return g()\n}\nfun forward<F: Fn() -> i32>(f: F): i32 {\n    return run(f)\n}");
}

#[test]
fn moving_a_copy_capture_is_only_a_read() {
    hir_of("fun apply<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    val n: i32 = 1\n    return apply({ -> move n })\n}");
}

#[test]
fn a_view_closure_cannot_be_stored_in_an_enum_payload_or_returned_through_a_call() {
    let some = "fun main() {\n    val n = 3\n    val slot = Some({ -> n })\n}";
    assert!(diags_of(some).iter().any(|d| d.message.contains("borrows its captures")), "{:?}", diags_of(some));
    let forwarded = "fun forward(f: () -> i32): () -> i32 {\n    return f\n}\nfun make(): () -> i32 {\n    val n = 5\n    return forward({ -> n })\n}";
    assert!(diags_of(forwarded).iter().any(|d| d.message.contains("cannot return a closure that borrows")), "{:?}", diags_of(forwarded));
}

#[test]
fn an_editable_borrow_of_a_capture_makes_the_closure_fn_mut() {
    let src = "fun bump(a: &rw [i32; 1]) {\n    a[0] = a[0] + 1\n}\nfun apply<F: Fn() -> unit>(f: F) {\n    f()\n}\nfun main() {\n    var a = [1]\n    apply({ -> bump(&rw a) })\n}";
    assert!(diags_of(src).iter().any(|d| d.message.contains("FnMut")), "{:?}", diags_of(src));
}

#[test]
fn a_trailing_closure_must_match_the_type_an_earlier_argument_fixed() {
    let src = "fun both<F: Fn() -> i32>(a: F, b: F): i32 {\n    return a() + b()\n}\nfun main(): i32 {\n    return both({ -> 1 }) { -> 2 }\n}";
    assert!(!diags_of(src).is_empty());
}

#[test]
fn a_closure_calling_a_captured_fn_mut_is_fn_mut() {
    let src = "fun apply<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    var n = 0\n    val inner = { -> n = n + 1\n n }\n    return apply({ -> inner() })\n}";
    assert!(diags_of(src).iter().any(|d| d.message.contains("FnMut")), "{:?}", diags_of(src));
}

#[test]
fn moving_an_unannotated_literal_capture_is_a_read() {
    let src = "fun apply<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    val n = 1\n    return apply({ -> move n })\n}";
    hir_of(src);
}

#[test]
fn a_trailing_closure_that_borrows_is_a_view_when_returned() {
    let src = "fun forward(f: () -> i32): () -> i32 {\n    return f\n}\nfun make(): () -> i32 {\n    val n = 5\n    return forward() { -> n }\n}";
    assert!(!diags_of(src).is_empty());
}

#[test]
fn aliasing_a_captured_fn_mut_moves_it_so_the_closure_is_fn_once() {
    let src = "fun apply<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    var n = 0\n    val inner = { -> n = n + 1\n n }\n    return apply({ -> val alias = inner\n alias() })\n}";
    assert!(diags_of(src).iter().any(|d| d.message.contains("`FnOnce`")), "{:?}", diags_of(src));
}

#[test]
fn an_annotated_callable_keeps_its_kind() {
    let hdr = "fun apply<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    var n = 0\n";
    // `() -> i32` means `Fn`: a closure that assigns to a capture does not fit it, `FnMut() -> i32` does.
    let plain = format!("{hdr}    val inner: () -> i32 = {{ -> n = n + 1\n n }}\n    return apply({{ -> inner() }})\n}}");
    assert!(diags_of(&plain).iter().any(|d| d.message.contains("initializer for `inner`")), "{:?}", diags_of(&plain));
    let mutable = format!("{hdr}    val inner: FnMut() -> i32 = {{ -> n = n + 1\n n }}\n    return apply({{ -> inner() }})\n}}");
    assert!(diags_of(&mutable).iter().any(|d| d.message.contains("FnMut")), "{:?}", diags_of(&mutable));
    let reads = "fun main(): i32 {\n    val n = 1\n    val f: () -> i32 = { -> n }\n    val g: FnMut() -> i32 = { -> n }\n    return f() + g()\n}";
    hir_of(reads);
}

#[test]
fn an_alias_shadowed_in_a_nested_block_is_back_after_it() {
    let src = "fun apply<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    var n = 0\n    val inner = { -> n = n + 1\n n }\n    return apply({ -> val alias = inner\n if (true) {\n val alias = 0\n }\n alias() })\n}";
    assert!(diags_of(src).iter().any(|d| d.message.contains("`FnOnce`")), "{:?}", diags_of(src));
}

#[test]
fn a_func_parameter_may_hold_a_view_so_the_callee_cannot_return_or_branch_to_it() {
    let forward = "fun forward(f: () -> i32): () -> i32 {\n    return f\n}\nfun main(): i32 {\n    return 0\n}";
    assert!(diags_of(forward).iter().any(|d| d.message.contains("cannot return")), "{:?}", diags_of(forward));
    let branch = "fun pick(c: bool, a: () -> i32, b: () -> i32): () -> i32 {\n    return if (c) { a } else { b }\n}\nfun main(): i32 {\n    return 0\n}";
    assert!(diags_of(branch).iter().any(|d| d.message.contains("cannot return")), "{:?}", diags_of(branch));
    let tail = "fun main(): i32 {\n    val n = 1\n    val outer = { -> { -> n } }\n    return 0\n}";
    assert!(diags_of(tail).iter().any(|d| d.message.contains("cannot return")), "{:?}", diags_of(tail));
    // Calling the parameter is fine.
    hir_of("fun run(f: () -> i32): i32 {\n    return f()\n}\nfun main(): i32 {\n    val n = 1\n    return run({ -> n })\n}");
}

#[test]
fn an_owned_branch_alias_is_not_mistaken_for_an_outer_view_parameter_of_the_same_name() {
    let src = "fun pick(c: bool, f: () -> i32): () -> i32 {\n    return if (c) {\n        val f: () -> i32 = move { -> 1 }\n        val g = f\n        g\n    } else {\n        move { -> 2 }\n    }\n}\nfun main(): i32 {\n    return 0\n}";
    assert!(!diags_of(src).iter().any(|d| d.message.contains("borrows its captures")), "{:?}", diags_of(src));
}

#[test]
fn a_view_alias_is_rejected_through_nested_branch_tails() {
    let src = "fun pick(c: bool, d: bool, f: () -> i32): () -> i32 {\n    return if (c) {\n        val g = f\n        if (d) { g } else { g }\n    } else {\n        move { -> 0 }\n    }\n}\nfun main(): i32 {\n    return 0\n}";
    assert!(diags_of(src).iter().any(|d| d.message.contains("cannot return")), "{:?}", diags_of(src));
}

#[test]
fn a_long_chain_of_owned_branch_aliases_is_checked_in_linear_time() {
    let src = "fun pick(c: bool, f: () -> i32): () -> i32 {\n    return if (c) {\n        val g0: () -> i32 = move { -> 1 }\n        val g1 = if (c) { g0 } else { g0 }\n        val g2 = if (c) { g1 } else { g1 }\n        val g3 = if (c) { g2 } else { g2 }\n        val g4 = if (c) { g3 } else { g3 }\n        val g5 = if (c) { g4 } else { g4 }\n        val g6 = if (c) { g5 } else { g5 }\n        val g7 = if (c) { g6 } else { g6 }\n        val g8 = if (c) { g7 } else { g7 }\n        val g9 = if (c) { g8 } else { g8 }\n        val g10 = if (c) { g9 } else { g9 }\n        val g11 = if (c) { g10 } else { g10 }\n        val g12 = if (c) { g11 } else { g11 }\n        val g13 = if (c) { g12 } else { g12 }\n        val g14 = if (c) { g13 } else { g13 }\n        val g15 = if (c) { g14 } else { g14 }\n        val g16 = if (c) { g15 } else { g15 }\n        val g17 = if (c) { g16 } else { g16 }\n        val g18 = if (c) { g17 } else { g17 }\n        val g19 = if (c) { g18 } else { g18 }\n        val g20 = if (c) { g19 } else { g19 }\n        val g21 = if (c) { g20 } else { g20 }\n        val g22 = if (c) { g21 } else { g21 }\n        val g23 = if (c) { g22 } else { g22 }\n        val g24 = if (c) { g23 } else { g23 }\n        val g25 = if (c) { g24 } else { g24 }\n        g25\n    } else {\n        move { -> 2 }\n    }\n}\nfun main(): i32 {\n    return 0\n}";
    assert!(!diags_of(src).iter().any(|d| d.message.contains("borrows its captures")), "{:?}", diags_of(src));
}

#[test]
fn a_move_block_inside_a_closure_moves_its_capture_so_the_closure_is_fn_once() {
    let hdr = "class Node {\n    id: i32\n}\nfun once<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    val n = Node(1)\n";
    let moves = format!("{hdr}    return once({{ ->\n        move (n) {{ println(\"x\") }}\n        0\n    }})\n}}");
    assert!(diags_of(&moves).iter().any(|d| d.message.contains("FnOnce")), "{:?}", diags_of(&moves));
}

#[test]
fn building_a_nested_move_closure_moves_its_captures_so_the_outer_closure_is_fn_once() {
    let src = "class Node {\n    id: i32\n}\nfun once<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    val n = Node(1)\n    return once({ ->\n        val g = move (n) { -> n.id }\n        g()\n    })\n}";
    assert!(diags_of(src).iter().any(|d| d.message.contains("FnOnce")), "{:?}", diags_of(src));
}

#[test]
fn a_move_block_without_a_capture_list_moves_what_it_uses_so_the_closure_is_fn_once() {
    let src = "class Node {\n    id: i32\n}\nfun once<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    val n = Node(1)\n    return once({ ->\n        move {\n            val id = n.id\n        }\n        0\n    })\n}";
    assert!(diags_of(src).iter().any(|d| d.message.contains("FnOnce")), "{:?}", diags_of(src));
}

#[test]
fn a_nested_closure_that_writes_only_its_own_local_leaves_the_outer_closure_fn() {
    let src = "fun once<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    val y = 1\n    return once({ ->\n        var x = 0\n        val g = { -> x = x + 1\n            y }\n        g() })\n}";
    hir_of(src);
}

#[test]
fn a_nested_move_closure_that_writes_its_copy_leaves_the_outer_closure_fn() {
    let src = "fun once<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    var n = 1\n    return once({ ->\n        var g = move (n) { -> n = n + 1\n            n }\n        g() })\n}";
    hir_of(src);
}

#[test]
fn a_nested_closure_parameter_shadows_an_outer_alias() {
    let src = "fun once<F: FnOnce() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    var n = 0\n    val f = { -> n = n + 1\n        n }\n    return once({ ->\n        val h = f\n        val g: (() -> i32) -> i32 = { h -> h() }\n        0 })\n}";
    hir_of(src);
}

#[test]
fn a_closure_that_pushes_into_a_vec_is_fnmut_and_a_read_only_one_is_fn() {
    let hdr = "fun run<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\n";
    let main = |body: &str| format!("{hdr}fun main(): i32 {{\n    var v = Vec::<i32>()\n    return {body}\n}}\n");
    hir_of(&main("run({ -> v.len() })"));
    assert!(diags_of(&main("run({ -> v.push(1)\n 0 })")).iter().any(|d| d.message.contains("FnMut")));
}

#[test]
fn a_user_vec_class_with_its_own_push_does_not_make_a_closure_fnmut() {
    let src = "class Vec {\n    n: i32\n    fun push(): i32 {\n        return this.n\n    }\n}\nfun run<F: Fn() -> i32>(f: F): i32 {\n    return f()\n}\nfun main(): i32 {\n    val v = Vec(3)\n    return run({ -> v.push() })\n}\n";
    hir_of(src);
}

#[test]
fn capture_work_scales_linearly_with_undo_stack() {
    use crate::ast::BindingKind;
    use crate::hir::{HirBlock, HirExpr, HirExprKind, HirStmt, UseKind};
    use crate::ty::{ClosureKind, TyId};
    use crate::typeck::captures::{analyze, capture_work, reset_capture_work};

    let ty_i32 = hir_of("fun f(): i32 { return 0 }").functions[0].return_ty;
    let block = |stmts| HirBlock { stmts, statement_spans: Vec::new(), span: None, unsafe_: false };
    let ident = |name: String| HirExpr::new(HirExprKind::Ident { name, use_kind: UseKind::Local }, ty_i32);
    let measure_hir = |body: &HirBlock, outer: &dyn Fn(&str) -> Option<TyId>| {
        reset_capture_work();
        let _ = analyze(false, &[], body, outer, |_| true, |_| ClosureKind::Fn, |_| false);
        capture_work()
    };

    // Control (#10): end-to-end function without closures incurs exact zero capture work.
    reset_capture_work();
    let _ = hir_of("fun main(): i32 {\n    val x = 1\n    return x\n}\n");
    let ctrl = capture_work();
    assert_eq!((ctrl.visits, ctrl.declared_ops, ctrl.alias_ops, ctrl.undo_ops), (0, 0, 0, 0));

    // Workload #1: single closure capturing N bindings (measured on real HIR via `hir_of`, N=100/1000/10000).
    let one_closure = |n: usize| {
        let decls: String = (0..n).map(|i| format!("    val v{i} = {i}\n")).collect();
        let reads: String = (0..n).map(|i| format!("        val s{i} = v{i}\n")).collect();
        format!("fun main(): i32 {{\n{decls}    val f: () -> i32 = {{ ->\n{reads}        0\n    }}\n    return f()\n}}\n")
    };
    let measure_src = |src: &str| {
        reset_capture_work();
        let _ = hir_of(src);
        capture_work()
    };
    let (w1_100, w1_1000, w1_10000) = (measure_src(&one_closure(100)), measure_src(&one_closure(1000)), measure_src(&one_closure(10000)));
    assert!(w1_10000.visits <= w1_1000.visits * 12, "w1 visits: {w1_100:?} {w1_1000:?} {w1_10000:?}");

    // Workload #2: N independent closures (direct `captures::analyze` to avoid unrelated typeck #537).
    let many_closures = |n: usize| {
        let mut total = crate::typeck::captures::CaptureWork::default();
        let body = block(vec![HirStmt::Expr(ident("x".into()))]);
        for _ in 0..n {
            let w = measure_hir(&body, &|name| (name == "x").then_some(ty_i32));
            total.visits += w.visits;
            total.declared_ops += w.declared_ops;
            total.alias_ops += w.alias_ops;
            total.undo_ops += w.undo_ops;
        }
        total
    };
    let (w2_100, w2_1000, w2_10000) = (many_closures(100), many_closures(1000), many_closures(10000));
    assert!(w2_10000.visits <= w2_1000.visits * 12, "w2 visits: {w2_100:?} {w2_1000:?} {w2_10000:?}");

    // Workload #3: deeply nested closures (N=50, 100, 200 — bounded recursion depth, linear in N+C).
    let nested_closures = |n: usize| {
        let mut inner = block(vec![HirStmt::Expr(ident("x".into()))]);
        for i in 0..n {
            let clo = HirExpr::new(
                HirExprKind::Closure {
                    id: crate::span::AstId::DUMMY,
                    params: vec![crate::hir::HirParam { kind: crate::ast::BindingKind::Val, name: format!("p{i}"), ty: ty_i32 }],
                    body: inner,
                    is_move: false,
                    captures: Vec::new(),
                },
                ty_i32,
            );
            inner = block(vec![HirStmt::Expr(clo)]);
        }
        measure_hir(&inner, &|name| (name == "x").then_some(ty_i32))
    };
    let (w3_50, w3_100, w3_200) = (nested_closures(50), nested_closures(100), nested_closures(200));
    assert!(w3_200.visits <= w3_100.visits * 3, "w3 visits: {w3_50:?} {w3_100:?} {w3_200:?}");
    assert!(w3_200.undo_ops <= w3_100.undo_ops * 3, "w3 undo: {w3_50:?} {w3_100:?} {w3_200:?}");

    // Workload #4: N sequential scopes with bindings (proves undo stack avoids O(N*D) cloning).
    let seq_scopes = |n: usize| {
        let stmts: Vec<_> = (0..n)
            .map(|i| HirStmt::Block(block(vec![HirStmt::VarDecl { kind: BindingKind::Val, name: format!("s{i}"), ty: ty_i32, value: ident("x".into()) }])))
            .collect();
        let body = block(stmts);
        measure_hir(&body, &|name| (name == "x").then_some(ty_i32))
    };
    let (w4_100, w4_1000, w4_10000) = (seq_scopes(100), seq_scopes(1000), seq_scopes(10000));
    assert!(w4_10000.undo_ops <= w4_1000.undo_ops * 12, "w4 undo: {w4_100:?} {w4_1000:?} {w4_10000:?}");

    // Workload #5: long alias chain a0 -> a1 -> ... -> aN.
    let alias_chain = |n: usize| {
        let mut stmts = vec![HirStmt::VarDecl { kind: BindingKind::Val, name: "a0".into(), ty: ty_i32, value: ident("x".into()) }];
        for i in 1..n {
            stmts.push(HirStmt::VarDecl { kind: BindingKind::Val, name: format!("a{i}"), ty: ty_i32, value: ident(format!("a{}", i - 1)) });
        }
        let body = block(stmts);
        measure_hir(&body, &|name| (name == "x").then_some(ty_i32))
    };
    let (w5_100, w5_1000, w5_10000) = (alias_chain(100), alias_chain(1000), alias_chain(10000));
    assert!(w5_10000.alias_ops <= w5_1000.alias_ops * 12, "w5 alias: {w5_100:?} {w5_1000:?} {w5_10000:?}");

    eprintln!(
        "CAPTURE_WORK\ncontrol={ctrl:?}\nw1_100={w1_100:?} w1_1000={w1_1000:?} w1_10000={w1_10000:?}\nw2_100={w2_100:?} w2_1000={w2_1000:?} w2_10000={w2_10000:?}\nw3_50={w3_50:?} w3_100={w3_100:?} w3_200={w3_200:?}\nw4_100={w4_100:?} w4_1000={w4_1000:?} w4_10000={w4_10000:?}\nw5_100={w5_100:?} w5_1000={w5_1000:?} w5_10000={w5_10000:?}"
    );
}

#[test]
fn closure_capture_modes_are_independent_of_call_kind() {
    use crate::hir::CaptureMode::{ByAddress, ByValue, InPlace};
    use crate::hir::{HirAssignTarget, HirBlock, HirExpr, HirExprKind, HirStmt, Prim, UseKind};
    use crate::ty::{ClosureKind, TyCtx};
    use crate::typeck::captures::analyze;

    let mut tcx = TyCtx::new(&Default::default());
    let int = tcx.prim_id(Prim::I32);
    let handle = tcx.arena_ref(int);
    let ident = |name: &str, ty, use_kind| HirExpr::new(HirExprKind::Ident { name: name.into(), use_kind }, ty);
    let write = |name: &str, value| HirStmt::Assign { target: HirAssignTarget::Name { name: name.into() }, value };
    let outer_ty = |name: &str| match name {
        "counter" | "score" => Some(int),
        "resource" => Some(handle),
        _ => None,
    };

    for (label, is_move, writes, takes_handle, kind, expected) in [
        ("plain read", false, false, false, ClosureKind::Fn, vec![("score", ByValue)]),
        ("plain write", false, true, false, ClosureKind::FnMut, vec![("counter", ByAddress), ("score", ByAddress)]),
        ("plain move", false, false, true, ClosureKind::FnOnce, vec![("resource", InPlace), ("score", ByValue)]),
        ("mixed plain", false, true, true, ClosureKind::FnOnce, vec![("counter", ByAddress), ("resource", InPlace), ("score", ByValue)]),
        ("owned read", true, false, false, ClosureKind::Fn, vec![("score", InPlace)]),
        ("owned write", true, true, false, ClosureKind::FnMut, vec![("counter", InPlace), ("score", InPlace)]),
        ("mixed owned", true, true, true, ClosureKind::FnOnce, vec![("counter", InPlace), ("resource", InPlace), ("score", InPlace)]),
    ] {
        // An explicit move of a Copy capture is still a read. Visit the captures out of name order.
        let mut stmts = vec![HirStmt::Expr(ident("score", int, UseKind::Move))];
        if takes_handle {
            stmts.push(HirStmt::Expr(ident("resource", handle, UseKind::RefMove)));
        }
        if writes {
            stmts.push(write("counter", ident("score", int, UseKind::Copy)));
        }
        let body = HirBlock { stmts, statement_spans: Vec::new(), span: None, unsafe_: false };
        let (captures, actual_kind) = analyze(is_move, &[], &body, outer_ty, |ty| ty == int, |_| ClosureKind::Fn, |_| false);

        assert_eq!(actual_kind, kind, "{label}");
        let actual: Vec<_> = captures.iter().map(|(name, _, mode)| (name.as_str(), *mode)).collect();
        assert_eq!(actual, expected, "{label}");
    }
}

#[test]
fn p1_5_topo_order_dag_valid_shapes_and_cycle_rejection() {
    use crate::typeck::topo_order_dag;

    // Linear chain: 0 -> 1 -> 2 -> 3 (dependencies appear before dependents).
    let linear = vec![vec![1], vec![2], vec![3], vec![]];
    assert_eq!(topo_order_dag(&linear), Ok(vec![3, 2, 1, 0]));

    // Wide fan-out: 0 -> {1, 2, 3, 4}.
    let wide = vec![vec![1, 2, 3, 4], vec![], vec![], vec![], vec![]];
    let ord = topo_order_dag(&wide).expect("wide DAG ok");
    assert_eq!(ord.last(), Some(&0));
    assert_eq!(ord.len(), 5);

    // Diamond: 0 -> {1, 2}, 1 -> 3, 2 -> 3.
    let diamond = vec![vec![1, 2], vec![3], vec![3], vec![]];
    let ord = topo_order_dag(&diamond).expect("diamond DAG ok");
    let pos = |x: usize| ord.iter().position(|&v| v == x).unwrap();
    assert!(pos(3) < pos(1) && pos(3) < pos(2) && pos(1) < pos(0) && pos(2) < pos(0));

    // Deep chain (10,000 nodes, proves iterative DFS zero stack overflow).
    let n = 10_000;
    let mut deep: Vec<Vec<usize>> = (1..n).map(|i| vec![i]).collect();
    deep.push(vec![]);
    let ord = topo_order_dag(&deep).expect("deep DAG ok");
    assert_eq!(ord.len(), n);
    assert_eq!(ord[0], n - 1);
    assert_eq!(ord[n - 1], 0);

    // Self-edge rejected.
    assert_eq!(topo_order_dag(&[vec![0]]), Err((0, 0)));
    // 2-cycle rejected.
    assert_eq!(topo_order_dag(&[vec![1], vec![0]]), Err((1, 0)));
    // 3-cycle rejected.
    assert_eq!(topo_order_dag(&[vec![1], vec![2], vec![0]]), Err((2, 0)));
}

#[test]
fn p1_5_late_capture_mode_update_runs_when_closure_kind_stays_unchanged() {
    use crate::constants::ConstantTable;
    use crate::defs::DefTable;
    use crate::hir::{CaptureMode, Prim};
    use crate::span::AstId;
    use crate::ty::{ClosureKind, TyCtx};
    use crate::typeck::captures::{CaptureFact, ClosureSummary};
    use crate::typeck::env::Env;
    use crate::typeck::propagate_late_closure_summaries;
    use std::collections::HashMap;

    let mut tcx = TyCtx::new(&Default::default());
    let int = tcx.prim_id(Prim::I32);
    let fn_mut_ty = tcx.func_of(ClosureKind::FnMut, vec![], int);
    let clo_ty = tcx.closure(vec![], int, ClosureKind::FnOnce, false, vec![int, fn_mut_ty, int]);
    let crate::ty::TyData::Closure { id: cid, .. } = *tcx.data(clo_ty) else { unreachable!() };
    let ast_id = AstId(42);

    let defs = DefTable::build(&crate::ast::Program {
        constants: vec![],
        classes: vec![],
        enums: vec![],
        functions: vec![],
        traits: vec![],
        impls: vec![],
    });
    let fun_sigs = HashMap::new();
    let classes = HashMap::new();
    let enums = HashMap::new();
    let traits = HashMap::new();
    let impls = HashMap::new();
    let constants = ConstantTable::default();
    let mut env = Env::new(&defs, &mut tcx, &fun_sigs, &classes, &enums, &traits, &impls, &constants);

    // Closure was already `FnOnce` due to `c` (moved_explicit). After settle, `a` resolved to `FnMut`,
    // keeping `ClosureKind::FnOnce` UNCHANGED while requiring `a` to change `ByValue -> ByAddress`!
    env.closure_summaries.push(ClosureSummary {
        cid,
        ast_id,
        span: None,
        is_move: false,
        old_kind: ClosureKind::FnOnce,
        old_modes: vec![CaptureMode::InPlace, CaptureMode::ByValue, CaptureMode::ByValue],
        captures: vec![
            CaptureFact { name: "c".into(), ty: int, assigned: false, moved_explicit: true, called: false, read_value: false },
            CaptureFact { name: "a".into(), ty: fn_mut_ty, assigned: false, moved_explicit: false, called: true, read_value: false },
            CaptureFact { name: "b".into(), ty: int, assigned: false, moved_explicit: false, called: false, read_value: false },
        ],
        field_calls: vec![],
    });
    // Note: `c` is non-copy so `moved_non_copy` stays true; use a `Ref<i32>` so `is_trivially_copy` is false!
    let ref_ty = env.tcx.arena_ref(int);
    env.closure_summaries[0].captures[0].ty = ref_ty;

    let updated = propagate_late_closure_summaries(&mut env);
    assert!(env.diagnostics.is_empty(), "unexpected diagnostics: {:?}", env.diagnostics);
    assert_eq!(
        updated.get(&ast_id),
        Some(&vec![CaptureMode::InPlace, CaptureMode::ByAddress, CaptureMode::ByValue]),
        "CaptureMode must update even when ClosureKind stays FnOnce"
    );
}

#[test]
fn cr_alias_survives_plain_block_exit_and_edge_cases() {
    use crate::typeck::captures::analyze;
    use crate::hir::{HirAssignTarget, HirBlock, HirExpr, HirExprKind, HirStmt, Prim, UseKind};
    use crate::ty::{ClosureKind, TyCtx};

    // 1. Exact CodeRabbit reproducer checked through `typeck::check_with_members` (before sema's `move` prompt):
    //    var g: FnMut() -> i32 = mutator; g = pure; { g = mutator }; g()
    let src_repro = r#"
fun need_fn<F: Fn() -> i32>(f: F): i32 { return f() }
fun main(): i32 {
    var x = 0
    val mutator = move { ->
        x = x + 1
        x
    }
    val pure = move { -> 1 }
    val outer = { ->
        var g: FnMut() -> i32 = mutator
        g = pure
        {
            g = mutator
        }
        g()
    }
    return need_fn(outer)
}
"#;
    let (program, idx) = crate::parse_indexed(src_repro).expect("parse");
    let mut prog = program;
    crate::prelude::add_prelude(&mut prog, src_repro, idx.len() as u32);
    let tc = crate::typeck::check_with_members(&prog);
    assert!(
        tc.diagnostics.iter().any(|d| d.message.contains("`FnOnce`") && d.message.contains("`Fn`")),
        "CodeRabbit reproducer must reject outer (not Fn) in typeck: {:?}",
        tc.diagnostics
    );

    // 2. Unit coverage on captures::analyze: nested plain blocks, shadowing, conditional, loop,
    //    field alias, fresh closure, Fn/FnMut/FnOnce combinations, and untracked reassignment.
    let mut tcx = TyCtx::new(&Default::default());
    let int = tcx.prim_id(Prim::I32);
    let fn_ty = tcx.func_of(ClosureKind::Fn, vec![], int);
    let fnmut_ty = tcx.func_of(ClosureKind::FnMut, vec![], int);
    let fnonce_ty = tcx.func_of(ClosureKind::FnOnce, vec![], int);
    let bool_ty = tcx.prim_id(Prim::Bool);
    let ident = |n: &str, ty| HirExpr::new(HirExprKind::Ident { name: n.into(), use_kind: UseKind::Copy }, ty);
    let call_val = |n: &str, ty| HirExpr::new(HirExprKind::Call { callee: Box::new(ident(n, ty)), args: vec![] }, int);
    let decl = |n: &str, ty, v| HirStmt::VarDecl { kind: crate::ast::BindingKind::Var, name: n.into(), ty, value: v };
    let assign = |n: &str, v| HirStmt::Assign { target: HirAssignTarget::Name { name: n.into() }, value: v };
    let blk = |stmts| HirBlock { stmts, statement_spans: vec![], span: None, unsafe_: false };
    let outer_ty = |n: &str| match n {
        "pure" => Some(fn_ty),
        "mutator" => Some(fnmut_ty),
        "once_fn" => Some(fnonce_ty),
        "flag" => Some(bool_ty),
        _ => None,
    };
    let kind_of = |ty| tcx.closure_kind(ty).unwrap_or(ClosureKind::Fn);

    // Nested plain blocks preserving outer reassignment (Fn -> FnMut -> FnOnce).
    let nested = blk(vec![
        decl("g", fnonce_ty, ident("pure", fn_ty)),
        HirStmt::Block(blk(vec![HirStmt::Block(blk(vec![assign("g", ident("mutator", fnmut_ty))]))])),
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    assert_eq!(analyze(false, &[], &nested, outer_ty, |t| t == int, kind_of, |_| false).1, ClosureKind::FnOnce); // reading an `FnMut` moves it

    let nested_once = blk(vec![
        decl("g", fnonce_ty, ident("pure", fn_ty)),
        HirStmt::Block(blk(vec![assign("g", ident("once_fn", fnonce_ty))])),
        HirStmt::Expr(call_val("g", fnonce_ty)),
    ]);
    assert_eq!(analyze(false, &[], &nested_once, outer_ty, |t| t == int, kind_of, |_| false).1, ClosureKind::FnOnce);

    // Shadowing inside plain block must NOT overwrite outer `g`'s alias.
    let shadowed = blk(vec![
        decl("g", fnmut_ty, ident("pure", fn_ty)),
        HirStmt::Block(blk(vec![decl("g", fnmut_ty, ident("mutator", fnmut_ty))])),
        HirStmt::Expr(call_val("g", fn_ty)),
    ]);
    assert_eq!(analyze(false, &[], &shadowed, outer_ty, |t| t == int, kind_of, |_| false).1, ClosureKind::FnOnce); // reading an `FnMut` moves it

    // Fresh closure reassignment clears old alias without triggering Ambiguous.
    let fresh_clo = HirExpr::new(
        HirExprKind::Closure { id: crate::span::AstId::DUMMY, params: vec![], body: blk(vec![HirStmt::Expr(HirExpr::new(HirExprKind::Int { value: 1 }, int))]), is_move: false, captures: vec![] },
        fn_ty,
    );
    let fresh_body = blk(vec![
        decl("g", fn_ty, ident("pure", fn_ty)),
        assign("g", fresh_clo),
        HirStmt::Expr(call_val("g", fn_ty)),
    ]);
    let res = crate::typeck::captures::analyze_detailed(false, &[], &fresh_body, outer_ty, |t| t == int, kind_of, |_| false, |_| true);
    assert!(res.ambiguous_errors.is_empty(), "fresh closure overwrite must not be Ambiguous: {:?}", res.ambiguous_errors);

    // Non-closure untracked source overwriting a known alias fails closed as Ambiguous.
    let unknown_rhs = HirExpr::new(HirExprKind::Call { callee: Box::new(HirExpr::new(HirExprKind::Ident { name: "make_fn".into(), use_kind: UseKind::Local }, fn_ty)), args: vec![] }, fn_ty);
    let untracked = blk(vec![
        decl("g", fn_ty, ident("pure", fn_ty)),
        assign("g", unknown_rhs),
        HirStmt::Expr(call_val("g", fn_ty)),
    ]);
    let res_u = crate::typeck::captures::analyze_detailed(false, &[], &untracked, outer_ty, |t| t == int, kind_of, |_| false, |_| true);
    assert!(!res_u.ambiguous_errors.is_empty(), "known alias -> untracked non-closure must fail closed as Ambiguous");

    // Ambiguous set in branch must NOT vanish when exiting an enclosing plain block!
    let amb_persist = blk(vec![
        decl("g", fnmut_ty, ident("pure", fn_ty)),
        HirStmt::Block(blk(vec![HirStmt::Expr(HirExpr::new(
            HirExprKind::If { cond: Box::new(ident("flag", bool_ty)), then_block: blk(vec![assign("g", ident("mutator", fnmut_ty))]), else_block: None },
            int,
        ))])),
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    let res_a = crate::typeck::captures::analyze_detailed(false, &[], &amb_persist, outer_ty, |t| t == int, kind_of, |_| false, |_| true);
    assert!(!res_a.ambiguous_errors.is_empty(), "Ambiguous must persist across outer block exit");

    // Reassignment inside a loop escalates to Ambiguous and persists after loop exit.
    let loop_amb = blk(vec![
        decl("g", fnmut_ty, ident("pure", fn_ty)),
        HirStmt::While { cond: ident("flag", bool_ty), body: blk(vec![assign("g", ident("mutator", fnmut_ty))]) },
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    let res_l = crate::typeck::captures::analyze_detailed(false, &[], &loop_amb, outer_ty, |t| t == int, kind_of, |_| false, |_| true);
    assert!(!res_l.ambiguous_errors.is_empty(), "loop reassignment must stay Ambiguous");

    // Field alias updated inside nested plain block survives block exit.
    let field_expr = HirExpr::new(HirExprKind::ObjectField { receiver: Box::new(ident("holder", fnmut_ty)), class_name: "H".into(), name: "cb".into(), field_index: 0, safe: false, field_ty: fnmut_ty }, fnmut_ty);
    let field_outer = |n: &str| match n {
        "pure" => Some(fn_ty),
        "holder" => Some(fnmut_ty),
        _ => None,
    };
    let field_survives = blk(vec![
        decl("g", fnmut_ty, ident("pure", fn_ty)),
        HirStmt::Block(blk(vec![assign("g", field_expr)])),
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    assert_eq!(analyze(false, &[], &field_survives, field_outer, |t| t == int, kind_of, |_| false).1, ClosureKind::FnMut);
}

#[test]
fn p0_1_nested_closure_alias_isolation_and_edge_cases() {
    use crate::ast::{BinOp, BindingKind};
    use crate::hir::{HirAssignTarget, HirBlock, HirExpr, HirExprKind, HirParam, HirStmt, Prim, UseKind};
    use crate::span::AstId;
    use crate::typeck::captures::analyze_detailed;
    use crate::ty::{ClosureKind, TyCtx};

    let mut tcx = TyCtx::new(&Default::default());
    let int = tcx.prim_id(Prim::I32);
    let bool_ty = tcx.prim_id(Prim::Bool);
    let fn_ty = tcx.func_of(ClosureKind::Fn, vec![], int);
    let fnmut_ty = tcx.func_of(ClosureKind::FnMut, vec![], int);
    let fnonce_ty = tcx.func_of(ClosureKind::FnOnce, vec![], int);
    let take_fn_ty = tcx.func_of(ClosureKind::Fn, vec![fn_ty], int);
    let ident = |n: &str, ty| HirExpr::new(HirExprKind::Ident { name: n.into(), use_kind: UseKind::Copy }, ty);
    let call_val = |n: &str, ty| HirExpr::new(HirExprKind::Call { callee: Box::new(ident(n, ty)), args: vec![] }, int);
    let call_direct = |n: &str, args: Vec<HirExpr>, ty| HirExpr::new(
        HirExprKind::Call { callee: Box::new(HirExpr::new(HirExprKind::Ident { name: n.into(), use_kind: UseKind::Local }, ty)), args },
        int,
    );
    let decl = |n: &str, ty, v| HirStmt::VarDecl { kind: BindingKind::Var, name: n.into(), ty, value: v };
    let assign = |n: &str, v| HirStmt::Assign { target: HirAssignTarget::Name { name: n.into() }, value: v };
    let blk = |stmts| HirBlock { stmts, statement_spans: vec![], span: None, unsafe_: false };
    let clo = |params: Vec<HirParam>, body: HirBlock, is_move: bool| {
        HirExpr::new(HirExprKind::Closure { id: AstId::DUMMY, params, body, is_move, captures: vec![] }, fn_ty)
    };
    let field_expr = |root: &str, ty| {
        HirExpr::new(HirExprKind::ObjectField { receiver: Box::new(ident(root, ty)), class_name: "H".into(), name: "cb".into(), field_index: 0, safe: false, field_ty: ty }, ty)
    };
    let outer_ty = |n: &str| match n {
        "pure" => Some(fn_ty),
        "mutator" => Some(fnmut_ty),
        "once_fn" => Some(fnonce_ty),
        "flag" => Some(bool_ty),
        "sink" => Some(take_fn_ty),
        "holder" => Some(fnmut_ty),
        _ => None,
    };
    let kind_of = |ty| tcx.closure_kind(ty).unwrap_or(ClosureKind::Fn);
    let run = |body: &HirBlock| analyze_detailed(false, &[], body, outer_ty, |t| t == int, kind_of, |_| false, |_| true);

    // 1. Dormant nested closure never called: `var g = mutator; val d = { -> g = pure }; g()`
    //    MUST NOT downgrade `g` to `pure` (must fail closed as Ambiguous).
    let dormant = blk(vec![
        decl("g", fnmut_ty, ident("mutator", fnmut_ty)),
        decl("d", fn_ty, clo(vec![], blk(vec![assign("g", ident("pure", fn_ty))]), false)),
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    let r = run(&dormant);
    assert!(!r.ambiguous_errors.is_empty(), "dormant nested closure must not overwrite outer alias `mutator` with `pure` (got kind={:?}, errs={:?})", r.kind, r.ambiguous_errors);

    // 2. Nested closure called before alias use: fail-closed (no interprocedural flow tracking).
    let called_before = blk(vec![
        decl("g", fnmut_ty, ident("mutator", fnmut_ty)),
        decl("d", fn_ty, clo(vec![], blk(vec![assign("g", ident("pure", fn_ty))]), false)),
        HirStmt::Expr(call_val("d", fn_ty)),
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    assert!(!run(&called_before).ambiguous_errors.is_empty(), "called nested closure reassigning outer alias must fail closed");

    // 3. Nested closure called conditionally.
    let cond_call = blk(vec![
        decl("g", fnmut_ty, ident("mutator", fnmut_ty)),
        decl("d", fn_ty, clo(vec![], blk(vec![assign("g", ident("pure", fn_ty))]), false)),
        HirStmt::Expr(HirExpr::new(
            HirExprKind::If { cond: Box::new(ident("flag", bool_ty)), then_block: blk(vec![HirStmt::Expr(call_val("d", fn_ty))]), else_block: None },
            int,
        )),
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    assert!(!run(&cond_call).ambiguous_errors.is_empty(), "conditionally called nested closure must fail closed");

    // 4. Nested closure passed to another function.
    let passed_away = blk(vec![
        decl("g", fnmut_ty, ident("pure", fn_ty)),
        decl("d", fn_ty, clo(vec![], blk(vec![assign("g", ident("mutator", fnmut_ty))]), false)),
        HirStmt::Expr(call_direct("sink", vec![ident("d", fn_ty)], take_fn_ty)),
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    assert!(!run(&passed_away).ambiguous_errors.is_empty(), "escaped nested closure must fail closed");

    // 5. Deeply nested closures: `{ -> { -> g = pure } }; g()`.
    let deep = blk(vec![
        decl("g", fnmut_ty, ident("mutator", fnmut_ty)),
        decl("d", fn_ty, clo(vec![], blk(vec![HirStmt::Expr(clo(vec![], blk(vec![assign("g", ident("pure", fn_ty))]), false))]), false)),
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    assert!(!run(&deep).ambiguous_errors.is_empty(), "deeply nested closure must fail closed");

    // 6. All Fn / FnMut / FnOnce combinations (same alias stays precise; distinct aliases fail closed).
    for (init_name, init_ty, new_name, new_ty, want_amb, want_kind) in [
        ("pure", fn_ty, "mutator", fnmut_ty, true, ClosureKind::Fn),
        ("mutator", fnmut_ty, "pure", fn_ty, true, ClosureKind::Fn),
        ("pure", fn_ty, "once_fn", fnonce_ty, true, ClosureKind::Fn),
        ("once_fn", fnonce_ty, "pure", fn_ty, true, ClosureKind::Fn),
        ("mutator", fnmut_ty, "once_fn", fnonce_ty, true, ClosureKind::Fn),
        ("mutator", fnmut_ty, "mutator", fnmut_ty, false, ClosureKind::FnOnce),
        ("pure", fn_ty, "pure", fn_ty, false, ClosureKind::Fn),
        ("once_fn", fnonce_ty, "once_fn", fnonce_ty, false, ClosureKind::FnOnce),
    ] {
        let b = blk(vec![
            decl("g", fnonce_ty, ident(init_name, init_ty)),
            decl("d", fn_ty, clo(vec![], blk(vec![assign("g", ident(new_name, new_ty))]), false)),
            HirStmt::Expr(call_val("g", init_ty)),
        ]);
        let res = run(&b);
        if want_amb {
            assert!(!res.ambiguous_errors.is_empty(), "combo {init_name}->{new_name} must be Ambiguous");
        } else {
            assert!(res.ambiguous_errors.is_empty(), "combo {init_name}->{new_name} should stay unambiguous: {:?}", res.ambiguous_errors);
            assert_eq!(res.kind, want_kind, "combo {init_name}->{new_name} wrong kind");
        }
    }

    // 7. Local alias and field alias inside nested closure.
    let field_in_clo = blk(vec![
        decl("g", fnmut_ty, ident("pure", fn_ty)),
        decl("d", fn_ty, clo(vec![], blk(vec![assign("g", field_expr("holder", fnmut_ty))]), false)),
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    assert!(!run(&field_in_clo).ambiguous_errors.is_empty(), "field alias reassigned in nested closure must fail closed");

    let field_then_local = blk(vec![
        decl("g", fnmut_ty, field_expr("holder", fnmut_ty)),
        decl("d", fn_ty, clo(vec![], blk(vec![assign("g", ident("pure", fn_ty))]), false)),
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    assert!(!run(&field_then_local).ambiguous_errors.is_empty(), "field alias overwritten by local in nested closure must fail closed");

    // 8. Shadowing inside nested closure leaves outer alias untouched and unambiguous.
    let shadowed = blk(vec![
        decl("g", fnmut_ty, ident("mutator", fnmut_ty)),
        decl("d", fn_ty, clo(vec![], blk(vec![decl("g", fn_ty, ident("pure", fn_ty)), HirStmt::Expr(call_val("g", fn_ty))]), false)),
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    let rs = run(&shadowed);
    assert!(rs.ambiguous_errors.is_empty(), "shadowing inside nested closure must not trigger Ambiguous: {:?}", rs.ambiguous_errors);
    assert_eq!(rs.kind, ClosureKind::FnOnce); // reading an `FnMut` moves it

    // 9. Plain block reassignment still persists (Fn -> FnMut, FnMut -> Fn).
    let plain_to_mut = blk(vec![
        decl("g", fnmut_ty, ident("pure", fn_ty)),
        HirStmt::Block(blk(vec![assign("g", ident("mutator", fnmut_ty))])),
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    assert_eq!(run(&plain_to_mut).kind, ClosureKind::FnOnce); // reading an `FnMut` moves it
    let plain_to_pure = blk(vec![
        decl("g", fnmut_ty, ident("mutator", fnmut_ty)),
        HirStmt::Block(blk(vec![assign("g", ident("pure", fn_ty))])),
        HirStmt::Expr(call_val("g", fn_ty)),
    ]);
    let rp = run(&plain_to_pure);
    assert!(rp.ambiguous_errors.is_empty());
    assert_eq!(rp.kind, ClosureKind::FnOnce); // reading an `FnMut` moves it

    // 10. Short-circuit RHS (&&, ||, ?:) with nested closure / conditional assignment.
    for op in [BinOp::And, BinOp::Or, BinOp::Elvis] {
        let sc = blk(vec![
            decl("g", fnmut_ty, ident("mutator", fnmut_ty)),
            HirStmt::Expr(HirExpr::new(
                HirExprKind::Binary {
                    op: op.clone(),
                    lhs: Box::new(ident("flag", bool_ty)),
                    rhs: Box::new(HirExpr::new(
                        HirExprKind::If {
                            cond: Box::new(ident("flag", bool_ty)),
                            then_block: blk(vec![assign("g", ident("pure", fn_ty))]),
                            else_block: None,
                        },
                        bool_ty,
                    )),
                },
                bool_ty,
            )),
            HirStmt::Expr(call_val("g", fnmut_ty)),
        ]);
        assert!(!run(&sc).ambiguous_errors.is_empty(), "short-circuit {op:?} RHS must fail closed");
    }

    // 11. Existing Ambiguous fact must NOT be cleared by a later straight-line assignment
    //     (a dormant closure could still execute later and flip `g` back).
    let sticky_amb = blk(vec![
        decl("g", fnmut_ty, ident("pure", fn_ty)),
        decl("d", fn_ty, clo(vec![], blk(vec![assign("g", ident("mutator", fnmut_ty))]), false)),
        assign("g", ident("pure", fn_ty)),
        HirStmt::Expr(call_direct("sink", vec![ident("d", fn_ty)], take_fn_ty)),
        HirStmt::Expr(call_val("g", fnmut_ty)),
    ]);
    assert!(!run(&sticky_amb).ambiguous_errors.is_empty(), "Ambiguous set by dormant closure must stay sticky across straight-line reassign");

    // 12. End-to-end negative test through `typeck::check_with_members`: invalid `Fn` bound rejected.
    let src_neg = r#"
fun need_fn<F: Fn() -> i32>(f: F): i32 { return f() }
fun main(): i32 {
    var x = 0
    val mutator = move { ->
        x = x + 1
        x
    }
    val pure = move { -> 1 }
    val outer = { ->
        var g: FnMut() -> i32 = mutator
        val dormant = { -> g = pure }
        g()
    }
    return need_fn(outer)
}
"#;
    let (program, idx) = crate::parse_indexed(src_neg).expect("parse");
    let mut prog = program;
    crate::prelude::add_prelude(&mut prog, src_neg, idx.len() as u32);
    let tc = crate::typeck::check_with_members(&prog);
    assert!(
        !tc.diagnostics.is_empty(),
        "dormant nested closure overriding `mutator` with `pure` must be rejected when passed to `Fn`: {:?}",
        tc.diagnostics
    );
}
