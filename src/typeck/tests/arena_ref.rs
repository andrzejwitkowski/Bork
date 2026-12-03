use crate::hir::{HirAssignTarget, HirExprKind, HirStmt};

use super::{checked_of, diags_of, hir_of};

#[test]
fn records_construct_and_coerce_objects_into_ref_fields() {
    let (hir, tcx) = checked_of(
        r#"
class Node {
    name: String
    parent: ArenaRef<Node>
    next: ArenaRef<Node>
}

fun main() {
    val a = Node("A")
    val b = Node("B")
    a.next = b
    b.parent = a
    val copy: ArenaRef<Node> = a.next
    if val node = copy { node.name } else { "root" }
    when copy {
        Some(node) => { node.name }
        None => { "root" }
    }
}
"#,
    );

    assert_eq!(hir.classes.len(), 1);
    assert!(tcx.is_arena_ref(hir.classes[0].fields[1].ty));
    assert!(matches!(
        &hir.functions[0].body.stmts[0],
        HirStmt::VarDecl {
            value: crate::hir::HirExpr {
                kind: HirExprKind::ObjectConstruct { .. },
                ..
            },
            ..
        }
    ));
    assert!(matches!(
        &hir.functions[0].body.stmts[2],
        HirStmt::Assign {
            target: HirAssignTarget::Field { field, .. },
            value: crate::hir::HirExpr {
                kind: HirExprKind::RefCreate(_),
                ..
            },
        } if field == "next"
    ));
    assert!(matches!(
        &hir.functions[0].body.stmts[5],
        HirStmt::Expr(crate::hir::HirExpr {
            kind: HirExprKind::PresenceMatch { .. },
            ..
        })
    ));
}

#[test]
fn mutually_recursive_ref_fields_typecheck() {
    let (hir, tcx) = checked_of(
        r#"
class Parent { child: ArenaRef<Child> }
class Child { parent: ArenaRef<Parent> }
fun main() {
    val parent = Parent()
    val child = Child(parent)
    parent.child = child
}
"#,
    );
    assert_eq!(hir.classes.len(), 2);
    assert!(hir.classes.iter().all(|class| tcx.is_arena_ref(class.fields[0].ty)));
}

#[test]
fn ref_elvis_and_ref_arrays_typecheck() {
    let hir = hir_of(
        r#"
class Box { value: i32 }
fun main() {
    val item = Box(1)
    val missing: ArenaRef<Box> = None
    val present = missing ?: item
    val first: ArenaRef<Box> = item
    val refs = [first, None]
    val taken = refs[0]
}
"#,
    );
    assert!(!hir.functions.is_empty());
}

#[test]
fn arena_ref_requires_presence_match_before_field_access() {
    let diagnostics = diags_of(
        r#"
class Node { name: String }
fun main() {
    val node = Node("A")
    val ref: ArenaRef<Node> = node
    ref.name
}
"#,
    );

    assert!(diagnostics.iter().any(|diagnostic| diagnostic
        .message
        .contains("requires `if val`, `when`, or `?.`")));
}

#[test]
fn arena_ref_target_must_be_nonnullable_class() {
    for source in [
        "fun main() { val x: ArenaRef<String> = None }",
        "fun main() { val x: ArenaRef<[i32; 2]> = None }",
        "class Box { value: i32 }\nfun main() { val x: ArenaRef<Box?> = None }",
        "fun main() { val x: ArenaRef<i32> = None }",
        "class Box { value: i32 }\nfun main() { val x: ArenaRef<ArenaRef<Box>> = None }",
    ] {
        let result = crate::frontend::check(source);
        let diagnostics = result.diagnostics;
        assert!(
            diagnostics.iter().any(|diagnostic| diagnostic
                .message
                .contains("ArenaRef target must be a non-nullable class")),
            "missing ArenaRef target diagnostic for {source:?}: {diagnostics:?}"
        );
    }

    let hir = hir_of(
        "class Box { value: i32 }\nfun main() {\n val x: ArenaRef<Box> = Box(7)\n val y: ArenaRef<Box> = None\n}",
    );
    assert_eq!(hir.classes.len(), 1);

    assert_eq!(
        hir_of("fun main() {\n val text: String? = None\n text?.length\n}").classes.len(),
        0
    );
}

#[test]
fn safe_class_field_requires_arena_ref() {
    for source in [
        "class Box { value: i32 }\nfun main() {\n val box = Box(1)\n box?.value\n}",
        "class Box { value: i32 }\nfun main() {\n val item = Box(1)\n val reference: ArenaRef<Box> = item\n if val live = reference { live?.value }\n}",
        "class Box { value: i32 }\nfun main() {\n val maybe: Box? = None\n maybe?.value\n}",
    ] {
        let result = crate::frontend::check(source);
        assert!(
            result
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic
                    .message
                    .contains("?. on a class field requires ArenaRef<T>")),
            "missing safe class field diagnostic for {source:?}: {:?}",
            result.diagnostics
        );
    }

    let valid = hir_of(
        "class Box { value: i32 }\nfun main() {\n val item = Box(1)\n val reference: ArenaRef<Box> = item\n reference?.value\n}",
    );
    assert_eq!(valid.classes.len(), 1);
}

#[test]
fn chained_presence_resolves_bindings_sequentially() {
    let hir = hir_of("class Node { next: ArenaRef<Node> }\nfun use(r: ArenaRef<Node>) {\n if val (a = r, b = a.next) { b.next } else { r }\n}");
    assert!(!hir.functions.is_empty());
}

#[test]
fn chained_presence_reports_duplicate_and_forward_names() {
    for (header, expected) in [
        ("a = r, a = r", "duplicate conditional binding 'a'"),
        ("a = b.next, b = r", "unknown binding `b`"),
        ("a = r, b = 1", "presence matching requires ArenaRef<T>, got i32"),
    ] {
        let source = format!(
            "class Node {{ next: ArenaRef<Node> }}\nfun use(r: ArenaRef<Node>) {{ if val ({header}) {{}} }}"
        );
        let diagnostics = diags_of(&source);
        assert!(
            diagnostics.iter().any(|d| d.message.contains(expected)),
            "{diagnostics:?}"
        );
    }
}

#[test]
fn chained_presence_shadowing_and_scope() {
    hir_of("class Node { next: ArenaRef<Node> }\nfun use(a: ArenaRef<Node>) {\n if val (a = a, b = a.next) { b.next } else { a }\n a\n}");
    for body in [
        "if val (a = r, b = a.next) {} else { b.next }",
        "if val (a = r, b = a.next) {}\n b.next",
        "if val (a = r, b = a.next) { b = a }",
    ] {
        let diagnostics = diags_of(&format!(
            "class Node {{ next: ArenaRef<Node> }}\nfun use(r: ArenaRef<Node>) {{ {body} }}"
        ));
        assert!(!diagnostics.is_empty(), "{body}");
    }
}

#[test]
fn chained_presence_rejects_nonmanaged_sources_at_rhs_span() {
    for rhs in ["1", "Node()", "maybe", "a"] {
        let source = format!("class Node {{ next: ArenaRef<Node> }}\nfun use(r: ArenaRef<Node>, maybe: Node?) {{ if val (a = r, b = {rhs}) {{}} }}");
        let diagnostics = diags_of(&source);
        let diagnostic = diagnostics
            .iter()
            .find(|d| d.message.contains("presence matching requires ArenaRef<T>"))
            .expect("invalid source");
        let span = diagnostic.span.unwrap();
        assert_eq!(&source[span.start..span.end], rhs);
    }
}

#[test]
fn chained_presence_expression_requires_else_and_matching_types() {
    for (expression, message) in [
        ("if val (a = r, b = a.next) { 1 }", "requires an else"),
        (
            "if val (a = r, b = a.next) { 1 } else { true }",
            "expected i32",
        ),
    ] {
        let source = format!("class Node {{ next: ArenaRef<Node> }}\nfun use(r: ArenaRef<Node>) {{ val n: i32 = {expression} }}");
        let diagnostics = diags_of(&source);
        assert!(
            diagnostics.iter().any(|d| d.message.contains(message)),
            "{diagnostics:?}"
        );
    }
}

#[test]
fn when_invalid_source_diagnostic_keeps_operand_span() {
    let source = "fun use(x: i32) { when x {\n Some(live) => {}\n None => {}\n} }";
    let diagnostics = diags_of(source);
    let diagnostic = diagnostics
        .iter()
        .find(|d| d.message.contains("presence matching requires ArenaRef<T>"))
        .unwrap();
    let span = diagnostic.span.unwrap();
    assert_eq!(&source[span.start..span.end], "x");
}

#[test]
fn class_fields_cannot_keep_guard_borrows_after_cleanup() {
    let source = include_str!("../../../programs/check_fail/arena_refs/guard_borrow_field.bork");
    let diagnostics = diags_of(source);
    assert!(
        diagnostics.iter().any(|d| d
            .message
            .contains("borrowed references cannot be stored in class fields")),
        "{diagnostics:?}"
    );
}

// RFC 0008 D10: no compatibility alias. Replace this test when the adaptive `Ref<T>` lands (#386).
#[test]
fn old_ref_spelling_is_not_an_alias_for_arena_ref() {
    let diagnostics = diags_of("class Box { value: i32 }\nfun main() { val x: Ref<Box> = None }");
    assert!(
        diagnostics.iter().any(|d| d.message.contains("unknown named type `Ref`")),
        "{diagnostics:?}"
    );
}
