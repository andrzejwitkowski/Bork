//! Adaptive `Ref<T>` (RFC 0008 sections 3.1-3.3): the front end only. `ArenaRef<T>` keeps its own tests in `arena_ref.rs`.

use crate::hir::{HirExprKind, HirStmt};
use crate::ty::TyData;

use super::{checked_of, diags_of, hir_of, shown};

const NODE: &str = "class Node {\n    id: i32\n    parent: Ref<Node>\n    plain: ArenaRef<Node>\n}\n";

fn has(diagnostics: &[crate::diag::Diagnostic], text: &str) -> bool {
    diagnostics.iter().any(|d| d.message.contains(text))
}

#[test]
fn ref_and_arena_ref_are_distinct_types_that_print_as_written() {
    let (hir, tcx) = checked_of(&format!("{NODE}fun main() {{}}\n"));
    let (adaptive, plain) = (hir.classes[0].fields[1].ty, hir.classes[0].fields[2].ty);
    assert!(matches!(tcx.data(adaptive), TyData::AdapRef(_)));
    assert!(matches!(tcx.data(plain), TyData::ArenaRef(_)));
    assert_ne!(adaptive, plain, "distinct type identity");
    assert_eq!((shown(&tcx, adaptive).as_str(), shown(&tcx, plain).as_str()), ("Ref<Node>", "ArenaRef<Node>"));
    assert!(tcx.is_managed_ref(adaptive) && tcx.is_managed_ref(plain));
    assert!(tcx.is_adap_ref(adaptive) && !tcx.is_arena_ref(adaptive));
    assert!(tcx.is_arena_ref(plain) && !tcx.is_adap_ref(plain));
}

#[test]
fn object_none_and_some_coerce_into_a_ref_slot() {
    let (hir, _) = checked_of(&format!(
        "{NODE}fun main() {{\n    val a = Node(1, None, None)\n    val r: Ref<Node> = a\n    val n: Ref<Node> = None\n    val s: Ref<Node> = Some(a)\n}}\n"
    ));
    let kinds: Vec<_> = hir.functions[0].body.stmts.iter().filter_map(|s| match s {
        HirStmt::VarDecl { value, .. } => Some(&value.kind),
        _ => None,
    }).collect();
    assert!(matches!(kinds[1], HirExprKind::RefCreate(_)), "{:?}", kinds[1]);
    assert!(matches!(kinds[2], HirExprKind::None));
    assert!(matches!(kinds[3], HirExprKind::RefCreate(_)));
}

#[test]
fn arena_ref_converts_to_ref_with_an_explicit_hir_node() {
    let (hir, tcx) = checked_of(&format!(
        "{NODE}fun conv(a: ArenaRef<Node>): Ref<Node> {{\n    val r: Ref<Node> = a\n    return r\n}}\nfun main() {{}}\n"
    ));
    let HirStmt::VarDecl { value, .. } = &hir.functions[0].body.stmts[0] else { panic!("expected val") };
    let HirExprKind::ArenaToRef(source) = &value.kind else { panic!("expected ArenaToRef, got {:?}", value.kind) };
    assert!(tcx.is_adap_ref(value.ty) && tcx.is_arena_ref(source.ty), "the conversion changes the type, it is not a copy");
}

#[test]
fn ref_converts_to_arena_ref_with_an_explicit_hir_node() {
    let (hir, tcx) = checked_of(&format!(
        "{NODE}fun conv(r: Ref<Node>): ArenaRef<Node> {{\n    val a: ArenaRef<Node> = r\n    return a\n}}\nfun main() {{}}\n"
    ));
    let HirStmt::VarDecl { value, .. } = &hir.functions[0].body.stmts[0] else { panic!("expected val") };
    let HirExprKind::RefToArena(source) = &value.kind else { panic!("expected RefToArena, got {:?}", value.kind) };
    assert!(tcx.is_arena_ref(value.ty) && tcx.is_adap_ref(source.ty));
}

#[test]
fn conversions_apply_to_call_arguments_and_returns() {
    hir_of(&format!(
        "{NODE}fun take(r: Ref<Node>) {{}}\nfun give(r: Ref<Node>): ArenaRef<Node> {{ return r }}\nfun main() {{\n    val a: ArenaRef<Node> = Node(1, None, None)\n    take(a)\n}}\n"
    ));
}

#[test]
fn conversion_requires_the_same_target() {
    let d = diags_of(&format!(
        "{NODE}class Other {{\n    id: i32\n}}\nfun main() {{\n    val o: Ref<Other> = Other(1)\n    val a: ArenaRef<Node> = Node(1, None, None)\n    val bad: Ref<Other> = a\n}}\n"
    ));
    assert!(!d.is_empty());
}

#[test]
fn ref_is_not_unified_with_arena_ref() {
    // Containers and borrows must not convert implicitly: only a slot that expects a reference does.
    let vec = diags_of(&format!(
        "{NODE}fun main() {{\n    var v = Vec::<Ref<Node>>()\n    val a: ArenaRef<Node> = Node(1, None, None)\n    val w: Vec<ArenaRef<Node>> = v\n}}\n"
    ));
    assert!(!vec.is_empty(), "Vec<Ref<T>> must not become Vec<ArenaRef<T>>");
    let borrow = diags_of(&format!(
        "{NODE}fun f(r: &rw Ref<Node>) {{}}\nfun main() {{\n    var a: ArenaRef<Node> = Node(1, None, None)\n    f(&rw a)\n}}\n"
    ));
    assert!(!borrow.is_empty(), "no conversion through a writable borrow");
}

#[test]
fn generic_parameters_do_not_convert_between_kinds() {
    let d = diags_of(&format!(
        "{NODE}fun same<T>(a: T, b: T) {{}}\nfun main() {{\n    val a: ArenaRef<Node> = Node(1, None, None)\n    val r: Ref<Node> = a\n    same(a, r)\n}}\n"
    ));
    assert!(!d.is_empty(), "T cannot be both ArenaRef<Node> and Ref<Node>");
    // Substitution keeps the kind.
    let (hir, tcx) = checked_of(&format!("{NODE}fun id<T>(x: T): T {{ return x }}\nfun main() {{\n    val r: Ref<Node> = None\n    val s = id(r)\n}}\n"));
    let HirStmt::VarDecl { ty, .. } = &hir.functions[1].body.stmts[1] else { panic!("expected val") };
    assert!(tcx.is_adap_ref(*ty), "{}", shown(&tcx, *ty));
}

#[test]
fn ref_needs_observation_like_arena_ref() {
    let d = diags_of(&format!("{NODE}fun main() {{\n    val r: Ref<Node> = None\n    r.id\n}}\n"));
    assert!(has(&d, "requires `if val`, `when`, or `?.`"), "{d:?}");
    hir_of(&format!(
        "{NODE}fun main() {{\n    val a = Node(1, None, None)\n    val r: Ref<Node> = a\n    if val n = r {{ n.id }} else {{ 0 }}\n    when r {{\n        Some(n) => {{ n.id }}\n        None => {{ 0 }}\n    }}\n    r?.id\n}}\n"
    ));
}

#[test]
fn ref_appears_wherever_arena_ref_may() {
    hir_of(
        "class Node {\n    id: i32\n}\nenum E {\n    A(r: Ref<Node>),\n    B\n}\nclass Holder {\n    r: Ref<Node>\n}\nfun main() {\n    val n = Node(1)\n    var v = Vec::<Ref<Node>>()\n    v.push(n)\n    val e = E.A(n)\n    val h = Holder(n)\n    val r: Ref<Node> = n\n    val f: () -> i32 = move (r) { -> r?.id ?: 0 }\n}\n",
    );
}

#[test]
fn invalid_targets_and_nesting_are_rejected() {
    for source in [
        "fun main() { val x: Ref<i32> = None }",
        "fun main() { val x: Ref<String> = None }",
        "class Box { value: i32 }\nfun main() { val x: Ref<Box?> = None }",
    ] {
        let d = diags_of(source);
        assert!(has(&d, "Ref target must be a non-nullable class or enum"), "{source}: {d:?}");
    }
    for source in [
        "class Box { value: i32 }\nfun main() { val x: Ref<Ref<Box>> = None }",
        "class Box { value: i32 }\nfun main() { val x: Ref<ArenaRef<Box>> = None }",
        "class Box { value: i32 }\nfun main() { val x: ArenaRef<Ref<Box>> = None }",
    ] {
        let d = diags_of(source);
        assert!(has(&d, "is not supported in the first implementation"), "{source}: {d:?}");
    }
}

#[test]
fn equality_follows_the_slot_type() {
    hir_of(&format!(
        "{NODE}fun main() {{\n    val a = Node(1, None, None)\n    val x: Ref<Node> = a\n    val y: Ref<Node> = a\n    val same = x == y\n}}\n"
    ));
    let d = diags_of(&format!(
        "{NODE}fun main() {{\n    val a = Node(1, None, None)\n    val x: Ref<Node> = a\n    val y: ArenaRef<Node> = a\n    val same = x == y\n}}\n"
    ));
    assert!(!d.is_empty(), "comparing the two kinds needs an explicit conversion");
}

#[test]
fn ref_is_a_reserved_word_again() {
    let d = diags_of("fun main() { val x: Ref = None }");
    assert!(!d.is_empty());
}

fn gate_messages(source: &str) -> Vec<String> {
    let result = crate::frontend::check(source);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    crate::codegen_gate::gate(&result.hir.unwrap(), &result.report.unwrap(), &result.tcx).into_iter().map(|d| d.message).collect()
}

#[test]
fn codegen_gate_rejects_adaptive_ref_wherever_it_hides() {
    let decl = "class Node {\n    id: i32\n}\n";
    for (what, source) in [
        ("a local", format!("{decl}fun main() {{\n    val r: Ref<Node> = None\n}}\n")),
        ("a parameter", format!("{decl}fun f(r: Ref<Node>) {{}}\nfun main() {{\n    f(None)\n}}\n")),
        ("a class field", format!("class Holder {{\n    r: Ref<Holder>\n}}\nfun main() {{ val h = Holder(None) }}\n")),
        ("an enum payload", format!("{decl}enum E {{\n    A(r: Ref<Node>),\n    B\n}}\nfun main() {{ val e = E.B }}\n")),
        ("a Vec element", format!("{decl}fun main() {{\n    var v = Vec::<Ref<Node>>()\n}}\n")),
        ("a closure capture", format!("{decl}fun main() {{\n    val n = Node(1)\n    val r: Ref<Node> = n\n    val f: () -> i32 = move (r) {{ -> r?.id ?: 0 }}\n}}\n")),
        ("a generic instance", format!("{decl}fun id<T>(x: T): T {{ return x }}\nfun main() {{\n    val r: Ref<Node> = None\n    val s = id(r)\n}}\n")),
        ("a conversion", format!("{decl}fun main() {{\n    val a: ArenaRef<Node> = Node(1)\n    val r: Ref<Node> = a\n}}\n")),
    ] {
        let messages = gate_messages(&source);
        assert!(messages.iter().any(|m| m.contains("adaptive `Ref<T>` is not supported by codegen yet")), "{what}: {messages:?}");
    }
}

#[test]
fn codegen_gate_still_accepts_arena_ref_programs() {
    let messages = gate_messages("class Node {\n    id: i32\n}\nfun main() {\n    val n = Node(1)\n    val r: ArenaRef<Node> = n\n    var v = Vec::<ArenaRef<Node>>()\n    v.push(r)\n}\n");
    assert!(messages.is_empty(), "{messages:?}");
}
