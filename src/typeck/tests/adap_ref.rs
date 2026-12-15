//! Adaptive `Ref<T>` (RFC 0008 sections 3.1-3.3): front-end typing, conversions and the codegen gate. `ArenaRef<T>` keeps its own tests in `arena_ref.rs`.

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
    let mut result = crate::frontend::check(source);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    // `gate` returns no diagnostics when monomorphization fails; assert success explicitly so an empty
    // message list really means "the gate accepts this shape".
    crate::mono::monomorphize(&hir, &mut result.tcx, &report).expect("monomorphization must succeed for an accepted shape");
    crate::codegen_gate::gate(&hir, &report, &result.tcx).into_iter().map(|d| d.message).collect()
}

#[test]
fn codegen_gate_accepts_adaptive_ref_shapes() {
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
        assert!(messages.is_empty(), "{what}: {messages:?}");
    }
}

#[test]
fn codegen_gate_still_accepts_arena_ref_programs() {
    let messages = gate_messages("class Node {\n    id: i32\n}\nfun main() {\n    val n = Node(1)\n    val r: ArenaRef<Node> = n\n    var v = Vec::<ArenaRef<Node>>()\n    v.push(r)\n}\n");
    assert!(messages.is_empty(), "{messages:?}");
}

fn conversions_in(source: &str) -> Vec<&'static str> {
    use crate::hir::{ChildMut, HirBlock, HirExpr};
    fn block(b: &mut HirBlock, out: &mut Vec<&'static str>) {
        for stmt in &mut b.stmts {
            stmt.children_mut().into_iter().for_each(|c| child(c, out));
        }
    }
    fn child(c: ChildMut<'_>, out: &mut Vec<&'static str>) {
        match c {
            ChildMut::Expr(e) => expr(e, out),
            ChildMut::Block(b) => block(b, out),
        }
    }
    fn expr(e: &mut HirExpr, out: &mut Vec<&'static str>) {
        match &e.kind {
            HirExprKind::ArenaToRef(_) => out.push("ArenaToRef"),
            HirExprKind::RefToArena(_) => out.push("RefToArena"),
            HirExprKind::None => out.push("None"),
            _ => {}
        }
        e.children_mut().into_iter().for_each(|c| child(c, out));
    }
    let mut hir = hir_of(source);
    let mut out = Vec::new();
    let function = hir.functions.iter_mut().find(|f| f.name == "pick").expect("a function named pick");
    block(&mut function.body, &mut out);
    out
}

#[test]
fn branches_of_a_value_if_convert_individually_toward_the_declared_type() {
    // Mixed kinds: the declared slot is `Ref<Node>`, so only the `ArenaRef` branch converts.
    let to_ref = conversions_in(&format!(
        "{NODE}fun pick(c: bool, a: ArenaRef<Node>, r: Ref<Node>): Ref<Node> {{\n    val out: Ref<Node> = if (c) {{ a }} else {{ r }}\n    return out\n}}\nfun main() {{}}\n"
    ));
    assert_eq!(to_ref, ["ArenaToRef"]);
    // And the other direction: an `ArenaRef` slot converts the `Ref` branch.
    let to_arena = conversions_in(&format!(
        "{NODE}fun pick(c: bool, a: ArenaRef<Node>, r: Ref<Node>): ArenaRef<Node> {{\n    val out: ArenaRef<Node> = if (c) {{ a }} else {{ r }}\n    return out\n}}\nfun main() {{}}\n"
    ));
    assert_eq!(to_arena, ["RefToArena"]);
}

#[test]
fn the_return_type_is_the_context_of_a_returned_branching_expression() {
    let converted = conversions_in(&format!(
        "{NODE}fun pick(c: bool, a: ArenaRef<Node>, r: Ref<Node>): Ref<Node> {{\n    return if (c) {{ a }} else {{ r }}\n}}\nfun main() {{}}\n"
    ));
    assert_eq!(converted, ["ArenaToRef"]);
}

#[test]
fn none_in_a_branch_takes_the_declared_reference_kind() {
    let converted = conversions_in(&format!(
        "{NODE}fun pick(c: bool, a: ArenaRef<Node>): Ref<Node> {{\n    val out: Ref<Node> = if (c) {{ a }} else {{ None }}\n    return out\n}}\nfun main() {{}}\n"
    ));
    assert_eq!(converted, ["ArenaToRef", "None"]);
}

#[test]
fn when_and_if_val_branches_convert_toward_the_declared_type() {
    let when = conversions_in(&format!(
        "{NODE}fun pick(c: bool, a: ArenaRef<Node>, r: Ref<Node>): Ref<Node> {{\n    val out: Ref<Node> = when c {{\n        true => {{ a }}\n        false => {{ r }}\n    }}\n    return out\n}}\nfun main() {{}}\n"
    ));
    assert_eq!(when, ["ArenaToRef"]);
    let presence = conversions_in(&format!(
        "{NODE}fun pick(c: bool, a: ArenaRef<Node>, r: Ref<Node>): Ref<Node> {{\n    val out: Ref<Node> = if val n = r {{ a }} else {{ r }}\n    return out\n}}\nfun main() {{}}\n"
    ));
    assert_eq!(presence, ["ArenaToRef"]);
}

#[test]
fn mixed_branches_without_a_declared_reference_type_are_never_unified() {
    // No context, no conversion: as for any disagreeing branches the `if` is a unit statement, not a reference of
    // either kind, and no conversion node appears.
    let source = format!(
        "{NODE}fun pick(c: bool, a: ArenaRef<Node>, r: Ref<Node>) {{\n    val out = if (c) {{ a }} else {{ r }}\n}}\nfun main() {{}}\n"
    );
    let (hir, tcx) = checked_of(&source);
    let HirStmt::VarDecl { ty, .. } = &hir.functions.iter().find(|f| f.name == "pick").unwrap().body.stmts[0] else { panic!("expected val") };
    assert!(!tcx.is_managed_ref(*ty), "{}", shown(&tcx, *ty));
    assert!(conversions_in(&source).is_empty());
}

const GEN: &str = "class Node {\n    id: i32\n}\n";

#[test]
fn generic_ref_parameters_receive_arena_refs_through_a_conversion() {
    // `Ref<T>` parameter: the argument converts per call, and `T` is inferred from the target.
    let (hir, _) = checked_of(&format!(
        "{GEN}fun keep<T>(r: Ref<T>) {{}}\nfun main() {{\n    val a: ArenaRef<Node> = Node(1)\n    keep(a)\n    keep::<Node>(a)\n}}\n"
    ));
    let main = hir.functions.iter().find(|f| f.name == "main").unwrap();
    let converted = main.body.stmts.iter().filter(|s| matches!(s, HirStmt::Expr(e) if matches!(&e.kind, HirExprKind::Call { args, .. } if args.iter().any(|a| matches!(a.kind, HirExprKind::ArenaToRef(_)))))).count();
    assert_eq!(converted, 2, "{:?}", main.body.stmts);
}

#[test]
fn a_type_parameter_is_never_both_reference_kinds() {
    let d = diags_of(&format!(
        "{GEN}fun both<T>(a: Ref<T>, b: ArenaRef<T>) {{}}\nfun one<T>(a: T, b: Ref<T>) {{}}\nfun main() {{\n    val a: ArenaRef<Node> = Node(1)\n    one(a, a)\n}}\n"
    ));
    assert!(!d.is_empty(), "T = ArenaRef<Node> makes `Ref<T>` a nested reference: {d:?}");
}

#[test]
fn vec_elements_convert_one_by_one_and_the_vec_does_not() {
    hir_of(&format!(
        "{GEN}fun main() {{\n    val a: ArenaRef<Node> = Node(1)\n    var v = Vec::<Ref<Node>>()\n    v.push(a)\n    val r: Ref<Node> = Node(2)\n    var w = Vec::<ArenaRef<Node>>()\n    w.push(r)\n    val popped: Ref<Node> = v.pop()\n    val back: ArenaRef<Node> = v.get(0)\n}}\n"
    ));
}

#[test]
fn segvec_elements_convert_one_by_one_and_the_container_does_not() {
    hir_of(&format!(
        "{GEN}fun main() {{\n    val a: ArenaRef<Node> = Node(1)\n    var v = SegVec::<Ref<Node>>()\n    v.push(a)\n}}\n"
    ));
    let d = diags_of(&format!(
        "{GEN}fun main() {{\n    var v = SegVec::<Ref<Node>>()\n    val w: SegVec<ArenaRef<Node>> = v\n}}\n"
    ));
    assert!(!d.is_empty());
}

#[test]
fn conversion_nodes_survive_monomorphization() {
    let mut checked = crate::frontend::check(&format!(
        "{GEN}fun widen<T>(a: ArenaRef<T>): Ref<T> {{ return a }}\nfun main() {{\n    val a: ArenaRef<Node> = Node(1)\n    val r = widen(a)\n}}\n"
    ));
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
    let instance = mono.hir.functions.iter().find(|f| f.name == "widen<Node>").expect("instance widen<Node>");
    let HirStmt::Return { value: Some(value) } = &instance.body.stmts[0] else { panic!("expected return") };
    assert!(matches!(value.kind, HirExprKind::ArenaToRef(_)), "{:?}", value.kind);
    assert_eq!(shown(&checked.tcx, value.ty), "Ref<Node>");
}

#[test]
fn generic_fields_and_trait_matching_keep_the_reference_kind() {
    let (hir, tcx) = checked_of(&format!(
        "{GEN}class Cell<T> {{\n    value: T\n}}\ntrait Show {{\n    fun show(): i32\n}}\nimpl Show for Node {{\n    fun show(): i32 {{ return id }}\n}}\nfun main() {{\n    val r: Ref<Node> = Node(1)\n    val c = Cell(r)\n}}\n"
    ));
    let cell = hir.functions.iter().find(|f| f.name == "main").unwrap();
    let HirStmt::VarDecl { ty, .. } = &cell.body.stmts[1] else { panic!("expected val") };
    assert_eq!(shown(&tcx, *ty), "Cell<Ref<Node>>");
    // A bound on the target type is not satisfied by either reference kind.
    let d = diags_of(&format!(
        "{GEN}trait Show {{\n    fun show(): i32\n}}\nimpl Show for Node {{\n    fun show(): i32 {{ return id }}\n}}\nfun need<T: Show>(x: T) {{}}\nfun main() {{\n    val r: Ref<Node> = Node(1)\n    need(r)\n}}\n"
    ));
    assert!(!d.is_empty(), "Ref<Node> does not implement Show: {d:?}");
}

#[test]
fn nullable_and_option_stay_distinct_from_both_reference_kinds() {
    // `Ref<T>` already carries presence: `Ref<T>?` is not a type, and `Option<Ref<T>>` is not a `Ref<T>`.
    assert!(!diags_of(&format!("{GEN}fun main() {{\n    val r: Ref<Node>? = None\n}}\n")).is_empty());
    let d = diags_of(&format!(
        "{GEN}fun main() {{\n    val r: Ref<Node> = Node(1)\n    val o: Option<Ref<Node>> = r\n}}\n"
    ));
    assert!(!d.is_empty(), "{d:?}");
    let d = diags_of(&format!(
        "{GEN}fun main() {{\n    val a: ArenaRef<Node> = Node(1)\n    val o: Option<Ref<Node>> = a\n}}\n"
    ));
    assert!(!d.is_empty(), "no conversion into an Option of a reference: {d:?}");
}

#[test]
fn codegen_gate_sees_transient_conversion_expressions() {
    // No declaration, signature or local mentions `Ref<T>`: only the type of the conversion expression does.
    let messages = gate_messages(&format!(
        "{GEN}fun id<T>(x: T): T {{ return x }}\nfun main() {{\n    val a: ArenaRef<Node> = Node(1)\n    id::<Ref<Node>>(a)\n}}\n"
    ));
    assert!(messages.is_empty(), "{messages:?}");
}

#[test]
fn analyses_still_report_arena_ref_errors_next_to_an_adaptive_ref() {
    // An unrelated function keeps its escape diagnostics although the program also uses an adaptive reference (#386
    // review): no function mentioning `Ref<T>` is skipped by the MIR analyses any more (#446).
    const ESCAPING: &str = "class P { n: i32 }\nclass A { x: P }\nclass H { a: A }\nfun main(): i32 {\n    var h = H(A(P(1)))\n    {\n        val inner = A(P(42))\n        h.a = move inner\n    }\n    return h.a.x.n\n}\n";
    let baseline: Vec<_> = crate::frontend::check(ESCAPING).diagnostics.into_iter().map(|d| d.message).collect();
    assert!(baseline.iter().any(|m| m.contains("is freed before the value that stores it")), "{baseline:?}");
    let with_adaptive = format!("{}class Node {{\n    id: i32\n}}\nfun lonely(): i32 {{\n    val r: Ref<Node> = None\n    return 0\n}}\n", ESCAPING.replace("    return h.a.x.n", "    lonely()\n    return h.a.x.n"));
    let messages: Vec<_> = crate::frontend::check(&with_adaptive).diagnostics.into_iter().map(|d| d.message).collect();
    assert_eq!(messages, baseline, "an unrelated adaptive function must not hide or add diagnostics");
}

#[test]
fn a_shadowed_none_or_some_is_read_as_a_value_in_a_reference_slot() {
    for kind in ["ArenaRef", "Ref"] {
        let source = format!(
            "class Node {{\n    id: i32\n}}\nclass H {{\n    r: {kind}<Node>\n}}\nfun pick(): i32 {{\n    val n = Node(1)\n    val None: {kind}<Node> = n\n    val h = H(None)\n    return 0\n}}\nfun main() {{}}\n"
        );
        let (hir, _) = checked_of(&source);
        let pick = hir.functions.iter().find(|f| f.name == "pick").unwrap();
        let HirStmt::VarDecl { value, .. } = &pick.body.stmts[2] else { panic!("expected val h") };
        let HirExprKind::ObjectConstruct { fields, .. } = &value.kind else { panic!("expected construct") };
        assert!(matches!(fields[0].kind, HirExprKind::Ident { .. }), "{kind}: the local `None` must be read, got {:?}", fields[0].kind);
    }
    // The shadow is converted like any other operand: an `ArenaRef` local named `None` into a `Ref` field.
    let (hir, _) = checked_of(
        "class Node {\n    id: i32\n}\nclass H {\n    r: Ref<Node>\n}\nfun pick(): i32 {\n    val n = Node(1)\n    val None: ArenaRef<Node> = n\n    val h = H(None)\n    return 0\n}\nfun main() {}\n",
    );
    let pick = hir.functions.iter().find(|f| f.name == "pick").unwrap();
    let HirStmt::VarDecl { value, .. } = &pick.body.stmts[2] else { panic!("expected val h") };
    let HirExprKind::ObjectConstruct { fields, .. } = &value.kind else { panic!("expected construct") };
    assert!(matches!(fields[0].kind, HirExprKind::ArenaToRef(_)), "{:?}", fields[0].kind);
}

#[test]
fn equality_between_the_kinds_is_rejected_through_branching_operands_too() {
    // The peer's type is an inference hint for `None` / `Some` only; no branch of an `if` / `if val` / `when` operand
    // becomes a conversion destination, in either direction, for `==` and `!=`, nested or not. `X` is the operand's
    // value: the other kind than the peer.
    let operands = [
        "if (c) { X } else { X }",
        "if (c) { if (c) { X } else { X } } else { X }",
        "if val n = X { X } else { X }",
        "when c {\n        true => { X }\n        false => { X }\n    }",
    ];
    for op in ["==", "!="] {
        for template in operands {
            // `ArenaRef` peer, `Ref` operand, and the reverse.
            for (peer, value) in [("a", "r"), ("r", "a")] {
                let operand = template.replace('X', value);
                for source in [
                    format!("{NODE}fun f(c: bool, a: ArenaRef<Node>, r: Ref<Node>): bool {{\n    return {peer} {op} {operand}\n}}\nfun main() {{}}\n"),
                    format!("{NODE}fun f(c: bool, a: ArenaRef<Node>, r: Ref<Node>): bool {{\n    return {operand} {op} {peer}\n}}\nfun main() {{}}\n"),
                ] {
                    let d = diags_of(&source);
                    assert!(has(&d, "equality operands must have the same type"), "{peer} {op} {operand}: {d:?}");
                }
            }
        }
    }
}

#[test]
fn equality_of_one_kind_and_none_still_checks() {
    hir_of(&format!(
        "{NODE}fun f(c: bool, a: ArenaRef<Node>, r: Ref<Node>): bool {{\n    val x = r == None\n    val y = None != r\n    val z = a == None\n    return if (c) {{ r == r }} else {{ a == a }}\n}}\nfun main() {{}}\n"
    ));
}

fn main_stmts(source: &str, name: &str) -> (crate::hir::HirProgram, crate::ty::TyCtx, String) {
    let (hir, tcx) = checked_of(source);
    (hir, tcx, name.to_string())
}

#[test]
fn a_shadowed_none_is_a_value_in_mixed_kind_equality_both_orders_and_kinds() {
    // The local `None` is an ordinary operand: neither the peer hint nor the slot may convert it.
    for (peer_kind, none_kind) in [("ArenaRef", "Ref"), ("Ref", "ArenaRef")] {
        for op in ["==", "!="] {
            for (lhs, rhs) in [("a", "None"), ("None", "a")] {
                let source = format!(
                    "{NODE}fun f(): bool {{\n    val a: {peer_kind}<Node> = Node(1)\n    val None: {none_kind}<Node> = Node(2)\n    return {lhs} {op} {rhs}\n}}\nfun main() {{}}\n"
                );
                let d = diags_of(&source);
                assert!(has(&d, "equality operands must have the same type"), "{peer_kind} vs shadowed {none_kind}: {lhs} {op} {rhs}: {d:?}");
            }
        }
    }
    // Same kind on both sides is fine, shadowed or not.
    hir_of(&format!(
        "{NODE}fun f(): bool {{\n    val a: Ref<Node> = Node(1)\n    val None: Ref<Node> = Node(2)\n    return a == None\n}}\nfun main() {{}}\n"
    ));
}

#[test]
fn unshadowed_none_and_some_keep_working_in_slots_and_equality() {
    let (hir, _) = checked_of(&format!(
        "{NODE}fun f(a: ArenaRef<Node>, r: Ref<Node>): bool {{\n    val x: Ref<Node> = None\n    val y: ArenaRef<Node> = Some(Node(1))\n    val z: Ref<Node> = Some(a)\n    return r == None && None != r && a == None && Some(a) != None\n}}\nfun main() {{}}\n"
    ));
    let f = hir.functions.iter().find(|f| f.name == "f").unwrap();
    let HirStmt::VarDecl { value, .. } = &f.body.stmts[0] else { panic!("expected val x") };
    assert!(matches!(value.kind, HirExprKind::None), "{:?}", value.kind);
    let HirStmt::VarDecl { value, .. } = &f.body.stmts[2] else { panic!("expected val z") };
    assert!(matches!(value.kind, HirExprKind::ArenaToRef(_)), "Some(a) into a Ref slot converts a: {:?}", value.kind);
}

#[test]
fn a_user_defined_some_is_a_call_in_reference_slots_and_equality() {
    // `Some` is a user function here: the call node must survive, with the slot's conversion on top.
    let to_ref = "fun Some(n: ArenaRef<Node>): ArenaRef<Node> { return n }\n";
    let (hir, _, _) = main_stmts(
        &format!("{NODE}{to_ref}fun f(a: ArenaRef<Node>): i32 {{\n    val r: Ref<Node> = Some(a)\n    return 0\n}}\nfun main() {{}}\n"),
        "f",
    );
    let f = hir.functions.iter().find(|f| f.name == "f").unwrap();
    let HirStmt::VarDecl { value, .. } = &f.body.stmts[0] else { panic!("expected val r") };
    let HirExprKind::ArenaToRef(inner) = &value.kind else { panic!("expected ArenaToRef, got {:?}", value.kind) };
    assert!(matches!(inner.kind, HirExprKind::Call { .. }), "the user's `Some` stays a Call: {:?}", inner.kind);

    // A `Some` returning the other kind than the peer: no conversion in equality, in either order and for `!=`.
    let to_arena = "fun Some(n: Ref<Node>): Ref<Node> { return n }\n";
    for op in ["==", "!="] {
        for (lhs, rhs) in [("a", "Some(r)"), ("Some(r)", "a")] {
            let d = diags_of(&format!(
                "{NODE}{to_arena}fun f(a: ArenaRef<Node>, r: Ref<Node>): bool {{\n    return {lhs} {op} {rhs}\n}}\nfun main() {{}}\n"
            ));
            assert!(has(&d, "equality operands must have the same type"), "{lhs} {op} {rhs}: {d:?}");
        }
    }
}

/// The source text a diagnostic points at.
fn spanned<'a>(source: &'a str, d: &crate::diag::Diagnostic) -> &'a str {
    let span = d.span.expect("diagnostic has a span");
    &source[span.start..span.end]
}

fn only<'a>(diagnostics: &'a [crate::diag::Diagnostic], text: &str) -> &'a crate::diag::Diagnostic {
    let found: Vec<_> = diagnostics.iter().filter(|d| d.message.contains(text)).collect();
    assert_eq!(found.len(), 1, "{text}: {diagnostics:?}");
    found[0]
}

#[test]
fn ref_diagnostics_have_the_expected_messages_and_spans() {
    let bad = "fun main() {\n    val x: Ref<i32> = None\n}\n";
    let d = diags_of(bad);
    let e = only(&d, "Ref target must be a non-nullable class or enum, got `i32`");
    assert_eq!(spanned(bad, e), "x");

    let nested = "class Node {\n    id: i32\n}\nfun main() {\n    val x: Ref<ArenaRef<Node>> = None\n}\n";
    let d = diags_of(nested);
    let e = only(&d, "nested `Ref<ArenaRef<Node>>` is not supported in the first implementation");
    assert_eq!(spanned(nested, e), "x");

    let field = format!("{NODE}fun main() {{\n    val r: Ref<Node> = None\n    r.id\n}}\n");
    let d = diags_of(&field);
    let e = only(&d, "field access on `Ref<Node>` requires `if val`, `when`, or `?.`");
    assert_eq!(spanned(&field, e), "r.id");

    let method = "class Node {\n    fun m() {}\n}\nfun main() {\n    val r: Ref<Node> = None\n    r.m()\n}\n";
    let d = diags_of(method);
    let e = only(&d, "method call on `Ref<Node>` requires `if val` or `when`");
    assert_eq!(spanned(method, e), "r.m"); // the callee, not the call
    assert!(!e.message.contains("?."), "a method call has no `?.` form: {}", e.message);
}

#[test]
fn ref_to_a_type_parameter_is_checked_at_the_call() {
    let ok = "fun keep<T>(x: Ref<T>) {}\nfun main() {}\n";
    assert!(crate::frontend::check(ok).diagnostics.is_empty());

    let bad = "fun keep<T>(x: Ref<T>) {}\nfun main() {\n    keep::<i32>(None)\n}\n";
    let d = diags_of(bad);
    let e = only(&d, "Ref target must be a non-nullable class or enum");
    assert!(e.message.contains("keep"), "{}", e.message);
    // The span is the call site (the callee in the call), not the generic definition (the note's span).
    assert_eq!(e.span.map(|s| s.start), bad.rfind("keep"), "{e:?}");
    assert!(e.notes.iter().any(|n| n.message.contains("generic definition")), "{e:?}");
}
