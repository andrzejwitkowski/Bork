//! Enum declarations and variant construction (#49).
use super::{diags_of, hir_of};

fn messages(src: &str) -> Vec<String> {
    diags_of(src).into_iter().map(|d| d.message).collect()
}

fn has(src: &str, needle: &str) {
    let all = messages(src);
    assert!(all.iter().any(|m| m.contains(needle)), "{needle}: {all:?}");
}

#[test]
fn variant_construction_lowers_to_enum_construct() {
    let hir = hir_of("enum Shape { Circle(r: f64), Empty }\nfun main() {\n    val a = Shape.Circle(1.0)\n    val b = Shape.Empty\n}\n");
    let main = hir.functions.iter().find(|f| f.name == "main").unwrap();
    let text = format!("{:?}", main.body);
    assert!(text.contains("EnumConstruct { enum_name: \"Shape\", variant: \"Circle\""), "{text}");
    assert!(text.contains("EnumConstruct { enum_name: \"Shape\", variant: \"Empty\""), "{text}");
}

#[test]
fn a_local_shadows_the_enum_name_in_a_path() {
    has(
        "enum Shape { Empty }\nclass P { x: i32 }\nfun main() {\n    val Shape = P(1)\n    val s = Shape.Empty\n}\n",
        "unknown field `Empty`",
    );
}

#[test]
fn mutual_by_value_recursion_through_a_class_is_rejected() {
    has("class A { e: E }\nenum E { V(a: A) }\nfun main() {}\n", "recursive by-value layout");
}

#[test]
fn ref_to_an_enum_breaks_the_cycle() {
    hir_of("enum List { Nil, Cons(head: i32, tail: ArenaRef<List>) }\nfun main() {}\n");
}

#[test]
fn payload_types_are_checked_when_the_enum_is_declared() {
    has("enum E { A(x: Missing) }\nfun main() {}\n", "unknown named type `Missing`");
    has("enum E { A(x: i32, x: i32) }\nfun main() {}\n", "duplicate field `x` in variant `E.A`");
}

#[test]
fn generic_arity_is_checked_for_enum_types() {
    has("enum Box<T> { V(v: T) }\nfun f(b: Box) {}\nfun main() {}\n", "expects 1 type argument");
}

#[test]
fn the_codegen_gate_accepts_enums() {
    for src in [
        "enum E { A }\nfun main() {\n    val e = E.A\n}\n",
        "enum E { A }\nfun f(e: E) {}\nfun main() {}\n",
        "enum E { A }\nclass C { e: ArenaRef<E> }\nfun main() {}\n",
    ] {
        let result = crate::frontend::check(src);
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let diagnostics = crate::codegen_gate::gate(&result.hir.unwrap(), &result.report.unwrap(), &result.tcx);
        assert!(diagnostics.is_empty(), "{src}: {diagnostics:?}");
    }
}

#[test]
fn the_codegen_gate_accepts_when_over_enums_and_rejects_when_over_ref() {
    let gate = |src: &str| {
        let result = crate::frontend::check(src);
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        crate::codegen_gate::gate(&result.hir.unwrap(), &result.report.unwrap(), &result.tcx)
    };
    let ok = gate("enum E { A(n: i32), B }\nfun f(e: &E): i32 {\n    return when e {\n        A(n) => { n }\n        B => { 0 }\n    }\n}\nfun main() {}\n");
    assert!(ok.is_empty(), "{ok:?}");
    // MIR reports the first unsupported construct of a function (`match-ref`; its `Some`/`None` arms are not reported too).
    let over_ref = "class N {\n    v: i32\n    next: ArenaRef<N>\n}\nfun main() {\n    val a = N(1)\n    val r: ArenaRef<N> = a.next\n    when r {\n        None => { }\n        Some(n) => { }\n    }\n}\n";
    let rejected = gate(over_ref);
    assert!(rejected.iter().any(|d| d.message.contains("`when` over a `ArenaRef`")), "{rejected:?}");
}

#[test]
fn variant_paths_ignore_safe_access_and_reject_explicit_type_args() {
    has("enum E { A(x: i32) }\nfun main() {\n    val e = E?.A(1)\n}\n", "unknown binding `E`");
    has("enum T<U> { L }\nfun main() {\n    val t: T<i32> = T.L::<i32>()\n}\n", "explicit type arguments on enum variants");
}

#[test]
fn arity_mismatch_is_one_error_and_no_partial_node() {
    assert_eq!(messages("enum E { A(x: i32, y: i32) }\nfun main() {\n    val e = E.A(1)\n}\n").len(), 1);
}

#[test]
fn explicit_type_arguments_on_a_variant_give_one_error() {
    let all = messages("enum Tree<U> { L }\nfun main() {\n    val t: Tree<i32> = Tree.L::<i32>()\n}\n");
    assert_eq!(all.len(), 1, "{all:?}");
}

#[test]
fn an_implicit_field_shadows_an_enum_in_a_path() {
    hir_of("enum E { A }\nclass P { x: i32 }\nclass C {\n    E: P\n    fun m(): i32 { return E.x }\n}\nfun main() {}\n");
}
