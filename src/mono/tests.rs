use super::*;
use crate::frontend::check;

fn run(src: &str) -> (Result<Mono, Vec<Diagnostic>>, TyCtx) {
    let mut checked = check(src);
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let hir = checked.hir.take().expect("clean check produces HIR");
    let report = checked.report.take().expect("clean check produces a report");
    let result = monomorphize(&hir, &mut checked.tcx, &report);
    (result, checked.tcx)
}

/// The diagnostics `bork check` reports for a program whose instances cannot be built. Both
/// `check` and `monomorphize` go through `collect_instances`, so this covers `bork build` too.
fn rejected(src: &str) -> Vec<Diagnostic> {
    let checked = check(src);
    assert!(!checked.diagnostics.is_empty(), "expected the program to be rejected");
    assert!(checked.hir.is_none(), "a rejected program has no HIR");
    checked.diagnostics
}

fn mono(src: &str) -> Mono {
    run(src).0.unwrap_or_else(|d| panic!("{d:?}"))
}

fn names(mono: &Mono) -> Vec<&str> {
    mono.instances.iter().map(|i| i.name.as_str()).collect()
}

fn function_names(mono: &Mono) -> Vec<&str> {
    mono.hir.functions.iter().map(|f| f.name.as_str()).collect()
}

const ID: &str = "fun id<T>(x: T): T {\n    return x\n}\n";
const PAIR: &str = "class Pair<A, B> {\n    a: A\n    b: B\n    fun first(): A {\n        return a\n    }\n}\n";

#[test]
fn each_distinct_argument_list_is_one_instance() {
    let m = mono(&format!("{ID}fun main() {{\n    val a = id(1)\n    val b = id(2)\n    val c = id(\"s\")\n}}\n"));
    assert_eq!(names(&m), ["main", "id<i32>", "id<String>"]);
    assert_eq!(function_names(&m), names(&m));
}

#[test]
fn unreachable_generics_produce_no_instance() {
    let m = mono(&format!("{ID}fun unused<T>(x: T) {{}}\nfun other() {{}}\nfun main() {{}}\n"));
    assert_eq!(names(&m), ["main"]);
}

#[test]
fn generic_calls_generic() {
    let src = format!("{ID}fun twice<T>(x: T): T {{\n    return id(id(x))\n}}\nfun main() {{\n    val a = twice(1)\n}}\n");
    assert_eq!(names(&mono(&src)), ["main", "twice<i32>", "id<i32>"]);
}

#[test]
fn mutual_recursion_terminates() {
    let src = "fun ping<T>(x: T, n: i32) {\n    if (n > 0) {\n        pong(x, n - 1)\n    }\n}\n\
               fun pong<T>(x: T, n: i32) {\n    if (n > 0) {\n        ping(x, n - 1)\n    }\n}\n\
               fun main() {\n    ping(1, 3)\n}\n";
    assert_eq!(names(&mono(src)), ["main", "ping<i32>", "pong<i32>"]);
}

#[test]
fn methods_and_classes_are_instantiated_per_argument_list() {
    let src = format!(
        "{PAIR}fun main() {{\n    val p = Pair(1, \"a\")\n    val q = Pair(true, true)\n    val x = p.first()\n    val y = q.first()\n}}\n"
    );
    let m = mono(&src);
    assert_eq!(names(&m), ["main", "Pair.first<i32,String>", "Pair.first<bool,bool>"]);
    let mut classes: Vec<&str> = m.hir.classes.iter().map(|c| c.name.as_str()).collect();
    classes.sort();
    assert_eq!(classes, ["Pair<bool,bool>", "Pair<i32,String>"]);
    assert!(m.hir.classes.iter().all(|c| c.generics.is_empty()));
}

#[test]
fn instance_bodies_use_the_instance_names() {
    let m = mono(&format!("{ID}fun main() {{\n    val a = id(1)\n}}\n"));
    let main = &m.hir.functions[0];
    let crate::hir::HirStmt::VarDecl { value, .. } = &main.body.stmts[0] else { panic!("expected a declaration") };
    let HirExprKind::Call { callee, .. } = &value.kind else { panic!("expected a call") };
    assert!(matches!(&callee.kind, HirExprKind::Ident { name, .. } if name == "id<i32>"));
}

#[test]
fn output_has_one_report_root_per_function_and_unique_node_ids() {
    let mut m = mono(&format!("{ID}fun main() {{\n    val a = id(1)\n    val b = id(\"s\")\n}}\n"));
    let labels: Vec<&str> = m.report.roots.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["fun main", "fun id<i32>", "fun id<String>"]);
    let mut ids = Vec::new();
    for function in &mut m.hir.functions {
        hir::rewrite(&mut function.body, &mut |ty| ty, &mut |e| ids.push(e.id));
    }
    let unique: HashSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "NodeIds must be unique across instances");
    assert!(!ids.contains(&crate::hir::NodeId::DUMMY));
}

#[test]
fn polymorphic_recursion_is_rejected() {
    let src = "class Box<T> {\n    v: T\n}\nfun f<T>(var x: T) {\n    f(Box(move x))\n}\nfun main() {\n    f(1)\n}\n";
    let diagnostics = rejected(src);
    assert!(diagnostics.iter().any(|d| d.message.contains("polymorphic recursion")), "{diagnostics:?}");
}

#[test]
fn a_parameter_missing_from_the_signature_is_reported() {
    let diagnostics = rejected("fun f<T>(): i32 {\n    return 1\n}\nfun main() {\n    f::<i32>()\n}\n");
    assert!(diagnostics.iter().any(|d| d.message.contains("not determined by its signature")), "{diagnostics:?}");
}

#[test]
fn no_type_parameter_survives() {
    let src = format!("{PAIR}{ID}fun main() {{\n    val p = Pair(1, \"a\")\n    val x = id(p.first())\n}}\n");
    let mut checked = check(&src);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mut m = monomorphize(&hir, &mut checked.tcx, &report).unwrap();
    assert!(no_params_left(&mut m.hir, &checked.tcx));
    // The generic input still has them, so the check is not vacuous.
    let mut generic = hir.clone();
    assert!(!no_params_left(&mut generic, &checked.tcx));
}

#[test]
fn class_arguments_inside_a_plain_class_are_emitted() {
    let src = format!("{PAIR}class Holder {{\n    p: Pair<i32, i32>\n}}\nfun main() {{\n    val h = Holder(Pair(1, 2))\n}}\n");
    let m = mono(&src);
    let classes: Vec<&str> = m.hir.classes.iter().map(|c| c.name.as_str()).collect();
    assert!(classes.contains(&"Pair<i32,i32>") && classes.contains(&"Holder"), "{classes:?}");
}

#[test]
fn doubling_polymorphic_recursion_is_rejected_with_a_bounded_message() {
    let src = "class Two<A, B> {\n    a: A\n    b: B\n}\nfun f<T>(x: T) {\n    f(Two(x, x))\n}\nfun main() {\n    f(1)\n}\n";
    let started = std::time::Instant::now();
    let diagnostics = rejected(src);
    assert!(diagnostics.iter().any(|d| d.message.contains("polymorphic recursion")), "{diagnostics:?}");
    assert!(diagnostics.iter().all(|d| d.message.len() < 500), "message is not bounded");
    assert!(started.elapsed().as_secs() < 5, "took {:?}", started.elapsed());
}

#[test]
fn class_instance_name_reaches_as_far_as_record_name() {
    let src = format!("{PAIR}fun main() {{\n    val p = Pair(1, \"a\")\n    val r: ArenaRef<Pair<i32, String>> = p\n}}\n");
    let mut checked = check(&src);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let main = hir.functions.iter().find(|f| f.name == "main").unwrap();
    let decl_ty = |index: usize| match &main.body.stmts[index] {
        crate::hir::HirStmt::VarDecl { ty, .. } => *ty,
        other => panic!("expected a declaration, got {other:?}"),
    };
    let (object, managed) = (decl_ty(0), decl_ty(1));
    let _ = monomorphize(&hir, &mut checked.tcx, &report).unwrap();
    let tcx = &checked.tcx;
    assert_eq!(class_instance_name(tcx, object).as_deref(), Some("Pair<i32,String>"));
    assert_eq!(class_instance_name(tcx, managed), None, "a ArenaRef has no record name");
    assert_eq!(tcx.record_name(managed), None);
}

#[test]
fn an_instance_that_makes_ref_of_a_non_class_is_rejected() {
    let src = "fun g<T>(x: T): ArenaRef<T> {\n    return None\n}\nfun main() {\n    val r = g(1)\n}\n";
    let diagnostics = rejected(src);
    assert!(
        diagnostics.iter().any(|d| d.message.contains("g<i32>") && d.message.contains("ArenaRef target")),
        "{diagnostics:?}"
    );
    assert!(diagnostics.iter().all(|d| d.span.is_some()), "{diagnostics:?}");
}

#[test]
fn an_instance_that_makes_vec_of_a_class_is_rejected() {
    let src = "class P {\n    n: i32\n}\nfun f<T>(x: T) {\n    var v = Vec::<T>()\n}\nfun main() {\n    f(P(1))\n}\n";
    let diagnostics = rejected(src);
    assert!(diagnostics.iter().any(|d| d.message.contains("`Vec` element")), "{diagnostics:?}");
}

#[test]
fn a_class_instance_with_an_ill_formed_field_is_rejected() {
    let src = "class Cell<T> {\n    next: ArenaRef<T>\n}\nfun main() {\n    val c: Cell<i32> = Cell(None)\n}\n";
    let diagnostics = rejected(src);
    assert!(diagnostics.iter().any(|d| d.message.contains("ArenaRef target")), "{diagnostics:?}");
}

#[test]
fn well_formed_ref_and_vec_instances_are_still_accepted() {
    let src = "class P {\n    n: i32\n}\nfun g<T>(x: T): ArenaRef<T> {\n    return None\n}\nfun f<T>(x: T) {\n    var v = Vec::<T>()\n}\nfun main() {\n    val r = g(P(1))\n    f(1)\n    f(\"s\")\n}\n";
    let m = mono(src);
    assert!(names(&m).contains(&"g<P>") && names(&m).contains(&"f<i32>") && names(&m).contains(&"f<String>"));
}

#[test]
fn every_ill_formed_type_of_one_instance_is_reported() {
    let src = "class P {\n    n: i32\n}\nfun f<A, B>(a: A, b: B): ArenaRef<A> {\n    var v = Vec::<B>()\n    return None\n}\nfun main() {\n    val r = f(1, P(1))\n}\n";
    let diagnostics = rejected(src);
    let in_instance = |needle: &str| diagnostics.iter().filter(|d| d.message.contains("f<i32,P>") && d.message.contains(needle)).count();
    assert_eq!((in_instance("ArenaRef target"), in_instance("`Vec` element")), (1, 1), "{diagnostics:?}");
}

#[test]
fn generic_enums_are_instantiated_per_argument_list() {
    let m = mono(
        "enum Maybe<T> {\n    Nothing,\n    Just(value: T),\n}\n\
         fun main() {\n    val a = Maybe.Just(1)\n    val b: Maybe<String> = Maybe.Just(\"s\")\n    val c: Maybe<i32> = Maybe.Nothing\n}\n",
    );
    let mut enums: Vec<&str> = m.hir.enums.iter().map(|e| e.name.as_str()).collect();
    enums.sort();
    assert_eq!(enums, ["Maybe<String>", "Maybe<i32>"]);
    let string = m.hir.enums.iter().find(|e| e.name == "Maybe<String>").unwrap();
    assert!(string.generics.is_empty());
    assert_eq!(string.variants[1].name, "Just");
    assert_eq!(string.variants[1].fields.len(), 1);
}

#[test]
fn enum_payloads_instantiate_the_classes_they_use() {
    let m = mono(&format!(
        "{PAIR}enum Holder {{\n    Has(p: Pair<i32, String>),\n    Empty,\n}}\nfun main() {{\n    val h = Holder.Empty\n}}\n"
    ));
    assert!(m.hir.classes.iter().any(|c| c.name == "Pair<i32,String>"));
    assert_eq!(m.hir.enums.len(), 1);
}

#[test]
fn a_parameter_that_only_appears_in_a_bound_is_not_monomorphized_yet() {
    // Typeck accepts `g::<C>()`; mono cannot recover `T` from the signature until dispatch (#58).
    let src = "trait Show {\n}\nclass C {\n    r: f64\n}\nimpl Show for C {\n}\nfun g<T: Show>() { }\nfun main() {\n    g::<C>()\n}\n";
    let diags = rejected(src);
    assert!(diags.iter().any(|d| d.message.contains("is not determined by its signature")), "{diags:?}");
}

const SHOW: &str = "trait Show {\n    fun show(): String\n}\nclass Circle {\n    r: f64\n}\nclass Square {\n    s: f64\n}\nclass Box<T> {\n    v: T\n}\nimpl Show for Circle {\n    fun show(): String { return \"c\" }\n}\nimpl Show for Square {\n    fun show(): String { return \"s\" }\n}\nimpl<T: Show> Show for Box<T> {\n    fun show(): String { return v.show() }\n}\nfun twice<T: Show>(t: &T): String { return t.show() }\n";

#[test]
fn a_trait_call_becomes_a_direct_call_of_the_impl_method_instance() {
    let m = mono(&format!(
        "{SHOW}fun main() {{\n    val c = Circle(1.0)\n    val s = Square(2.0)\n    val b = Box(Circle(3.0))\n    val x = twice(&c)\n    val y = twice(&s)\n    val z = twice(&b)\n}}\n"
    ));
    let names = names(&m);
    for expected in ["twice<Circle>", "twice<Square>", "twice<Box<Circle>>", "Show@0.show", "Show@1.show", "Show@2.show<Circle>"] {
        assert!(names.contains(&expected), "{expected}: {names:?}");
    }
    // No trait callee survives: every call is a call of a concrete function.
    let mut callees = Vec::new();
    for f in &m.hir.functions {
        let mut body = f.body.clone();
        crate::hir::rewrite(&mut body, &mut |ty| ty, &mut |e| {
            if let crate::hir::HirExprKind::Call { callee, .. } = &e.kind {
                if let crate::hir::HirExprKind::Ident { name, .. } = &callee.kind {
                    callees.push(name.clone());
                }
            }
        });
    }
    assert!(callees.iter().all(|c| !c.starts_with("Show.")), "{callees:?}");
}

#[test]
fn generic_impls_of_different_types_get_different_instances() {
    let m = mono(&format!(
        "{SHOW}fun main() {{\n    val a = Box(Circle(1.0))\n    val b = Box(Square(2.0))\n    val x = twice(&a)\n    val y = twice(&b)\n}}\n"
    ));
    let names = names(&m);
    for expected in ["Show@2.show<Circle>", "Show@2.show<Square>"] {
        assert!(names.contains(&expected), "{expected}: {names:?}");
    }
}

#[test]
fn a_trait_argument_and_a_method_parameter_are_both_part_of_the_instance() {
    let m = mono(
        "trait Conv<U> {\n    fun conv<V>(u: U, v: V): V\n}\nclass B {\n    n: i32\n}\nimpl Conv<i32> for B {\n    fun conv<W>(u: i32, v: W): W { return v }\n}\nfun main() {\n    val b = B(1)\n    val x = b.conv(5, true)\n    val y = b.conv(6, \"s\")\n}\n",
    );
    let names = names(&m);
    for expected in ["Conv@0.conv<bool>", "Conv@0.conv<String>"] {
        assert!(names.contains(&expected), "{expected}: {names:?}");
    }
}

const TWO_TRAITS: &str = "trait Other {\n    type Item\n}\ntrait Container {\n    type Item\n    fun get(): Self::Item\n}\nclass Foo {\n    v: i32\n}\nimpl Other for Foo {\n    type Item = String\n}\nimpl Container for Foo {\n    type Item = i32\n    fun get(): i32 { return this.v }\n}\nfun first<T: Container>(c: &T): T::Item {\n    return c.get()\n}\n";

#[test]
fn an_instance_returns_the_impls_associated_type_not_a_projection() {
    let (result, tcx) = run(&format!("{TWO_TRAITS}fun main() {{\n    val f = Foo(1)\n    val x = first(&f)\n}}\n"));
    let m = result.unwrap_or_else(|d| panic!("{d:?}"));
    let first = m.hir.functions.iter().find(|f| f.name == "first<Foo>").expect("first<Foo> is instantiated");
    // The other trait's `Item = String` comes first in the program; the bound picks `Container`'s.
    assert_eq!(tcx.display(first.return_ty).to_string(), "i32");
    assert!(m.hir.functions.iter().all(|f| f.params.iter().all(|p| !tcx.has_projection(p.ty)) && !tcx.has_projection(f.return_ty)));
}

#[test]
fn an_instance_of_a_generic_impls_projection_substitutes_the_impls_parameters() {
    let src = "trait Container {\n    type Item\n    fun get(): Self::Item\n}\nclass Box<T> {\n    v: T\n}\nimpl<T> Container for Box<T> {\n    type Item = T\n    fun get(): T { return this.v }\n}\nfun first<C: Container>(c: &C): C::Item {\n    return c.get()\n}\nfun main() {\n    val b = Box(\"s\")\n    val x = first(&b)\n}\n";
    let (result, tcx) = run(src);
    let m = result.unwrap_or_else(|d| panic!("{d:?}"));
    let first = m.hir.functions.iter().find(|f| f.name == "first<Box<String>>").expect("instantiated");
    assert_eq!(tcx.display(first.return_ty).to_string(), "String");
}

#[test]
fn a_trailing_closure_becomes_a_function_with_its_own_root() {
    let m = mono("fun apply(v: i32, f: (i32) -> i32): i32 {\n    return f(v)\n}\nfun main(): i32 {\n    val k = 3\n    return apply(2) { x -> x + k }\n}\n");
    assert_eq!(function_names(&m), ["main", "apply", "main$closure0"]);
    assert_eq!(m.report.roots.len(), 3);
    assert_eq!(m.report.roots[2].label, "fun main$closure0");
    // The closure's leading parameter is its capture `k`, then its own `x`.
    let lifted = &m.hir.functions[2];
    assert_eq!(lifted.params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["k", "x"]);
    // The call now passes it as a plain last argument.
    let main = &m.hir.functions[0];
    let found = format!("{:?}", main.body);
    assert!(!found.replace("MakeClosure", "").contains("Closure"), "{found}");
    let value = main.body.stmts.iter().find_map(|s| match s { crate::hir::HirStmt::Return { value: Some(e) } => Some(e), _ => None }).expect("return");
    let crate::hir::HirExprKind::Call { args, .. } = &value.kind else { panic!("{found}") };
    assert!(matches!(args.last().map(|a| &a.kind), Some(crate::hir::HirExprKind::MakeClosure { .. })), "{found}");
}

#[test]
fn nested_closures_are_lifted_inner_first() {
    let m = mono("fun apply(f: (i32) -> i32): i32 {\n    return f(1)\n}\nfun main(): i32 {\n    return apply() { a -> apply() { b -> a + b } }\n}\n");
    assert_eq!(function_names(&m), ["main", "apply", "main$closure0", "main$closure1"]);
}

#[test]
fn nested_sibling_closures_each_lift_with_their_own_captures_and_region() {
    let src = "fun apply(f: (i32) -> i32): i32 {\n    return f(1)\n}\nfun main(): i32 {\n    val a = 1\n    val b = 2\n    val c = 3\n    return apply() { x -> apply({ y -> y + a }) + apply() { z -> z + b + x } } + c\n}\n";
    let m = mono(src);
    assert_eq!(function_names(&m), ["main", "apply", "main$closure0", "main$closure1", "main$closure2"]);
    assert_eq!(m.report.roots.len(), m.hir.functions.len());
    let params = |i: usize| m.hir.functions[i].params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>();
    // Inner closures first, in source order, then the closure that contains them.
    assert_eq!(params(2), ["a", "y"]);
    assert_eq!(params(3), ["b", "x", "z"]);
    assert_eq!(params(4).last(), Some(&"x"));
    for (i, f) in m.hir.functions.iter().enumerate() {
        assert_eq!(m.report.roots[i].label, format!("fun {}", f.name));
    }
}

#[test]
fn instances_whose_nested_closures_differ_only_in_captures_get_distinct_names() {
    let src = "class Node {\n    id: i32\n}\nclass Other {\n    id: i32\n}\nclass Holder<T> {\n    v: T\n}\nfun outer<T>(h: T): i32 {\n    return 1\n}\nfun make<T>(t: T): i32 {\n    return outer(Holder(move (t) { -> val u = t\n        1 }))\n}\nfun main(): i32 {\n    return make(Node(1)) + make(Other(2))\n}\n";
    let m = mono(src);
    let outers: Vec<_> = names(&m).into_iter().filter(|n| n.starts_with("outer<")).collect();
    assert_eq!(outers.len(), 2, "{outers:?}");
    assert_ne!(outers[0], outers[1], "{outers:?}");
}

/// Monomorphizes `src` after `edit` has changed its arena report.
fn run_edited(src: &str, edit: impl FnOnce(&mut ArenaReport)) -> Result<Mono, Vec<Diagnostic>> {
    let mut checked = check(src);
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let hir = checked.hir.take().expect("clean check produces HIR");
    let mut report = checked.report.take().expect("clean check produces a report");
    edit(&mut report);
    monomorphize(&hir, &mut checked.tcx, &report)
}

/// Calls `edit` on every closure region below `node`, children first, with its position.
fn edit_closure_regions(node: &mut crate::sema::ArenaNode, seen: &mut usize, edit: &mut impl FnMut(usize, &mut crate::sema::ArenaNode)) {
    for child in &mut node.children {
        edit_closure_regions(child, seen, edit);
        if child.closure.is_some() {
            edit(*seen, child);
            *seen += 1;
        }
    }
}

const SIBLINGS: &str = "fun apply(f: (i32) -> i32): i32 {\n    return f(1)\n}\nfun main(): i32 {\n    val a = 3\n    val b = 4\n    val x = apply({ n -> n + a })\n    val y = apply() { n -> n + b }\n    return x + y\n}\n";

#[test]
fn closure_regions_are_matched_by_id_not_by_label() {
    let m = run_edited(SIBLINGS, |r| {
        edit_closure_regions(&mut r.roots[1], &mut 0, &mut |i, region| region.label = format!("renamed {i}"));
    })
    .expect("labels do not matter");
    assert_eq!(function_names(&m), ["main", "apply", "main$closure0", "main$closure1"]);
    // Each lifted function keeps the region of its own closure, in source order.
    let params = |f: &HirFunction| f.params.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
    assert_eq!(params(&m.hir.functions[2]), ["a", "n"]);
    assert_eq!(params(&m.hir.functions[3]), ["b", "n"]);
}

#[test]
fn a_closure_region_with_a_missing_or_duplicated_id_is_an_internal_error() {
    let missing = run_edited(SIBLINGS, |r| {
        edit_closure_regions(&mut r.roots[1], &mut 0, &mut |i, region| if i == 0 { region.closure = None });
    });
    assert!(missing.is_err());
    let duplicated = run_edited(SIBLINGS, |r| {
        let mut first = None;
        edit_closure_regions(&mut r.roots[1], &mut 0, &mut |i, region| if i == 0 { first = region.closure } else { region.closure = first });
    });
    assert!(duplicated.is_err());
}

#[test]
fn a_closure_inside_a_generic_function_gets_its_own_region_per_instance() {
    let src = "fun twice<T>(x: T): T {\n    val f = { -> x }\n    return f()\n}\nfun main(): i32 {\n    val a = twice(1)\n    val b = twice(1.5)\n    return a\n}\n";
    let m = mono(src);
    assert_eq!(m.report.roots.len(), m.hir.functions.len());
    let lifted: Vec<_> = m.hir.functions.iter().filter(|f| f.name.contains("$closure")).collect();
    assert_eq!(lifted.len(), 2, "{:?}", function_names(&m));
    // Each instance's closure captures `x` at that instance's type, and has a region of its own.
    assert_ne!(lifted[0].params[0].ty, lifted[1].params[0].ty);
    for f in lifted {
        let root = m.report.roots.iter().find(|r| r.label == format!("fun {}", f.name));
        assert!(root.is_some(), "no region for {}", f.name);
    }
}

#[test]
fn a_concrete_projection_in_a_callable_bound_selects_the_impl() {
    let src = "class Concrete {\n    value: i32\n}\ntrait Shape {\n    type Output\n}\nimpl Shape for Concrete {\n    type Output = i32\n}\ntrait Run {\n    fun run(): i32\n}\nclass Runner<F> {\n    f: F\n}\nimpl<F: Fn() -> Concrete::Output> Run for Runner<F> {\n    fun run(): i32 { return 7 }\n}\nfun main(): i32 {\n    val runner = Runner({ -> 42 })\n    return runner.run()\n}\n";
    mono(src);
}

fn assert_stored_closure_rejected(
    src: &str,
    instance_needle: &str,
    method: &str,
    call_needle: &str,
    note_needle: &str,
) {
    let diagnostics = rejected(src);
    let diag = diagnostics
        .iter()
        .find(|d| d.message.contains(instance_needle) && d.message.contains(crate::typeck::STORED_CLOSURE_ERROR))
        .unwrap_or_else(|| panic!("expected stored closure error for `{instance_needle}`, got {diagnostics:?}"));
    let call_span = diag.span.unwrap_or_else(|| panic!("expected primary instantiation span: {diag:?}"));
    let call_start = src.rfind(call_needle).unwrap_or_else(|| panic!("missing `{call_needle}` in:\n{src}"));
    assert_eq!(
        call_span.start, call_start,
        "wrong primary span `{}` for `{instance_needle}`: {diag:?}",
        &src[call_span.start..call_span.end]
    );
    assert!(call_span.end > call_span.start, "empty primary span: {diag:?}");
    let expected_note = format!("`{method}` stores a closure in this generic definition");
    let note = diag
        .notes
        .iter()
        .find(|n| n.message == expected_note)
        .unwrap_or_else(|| panic!("expected note `{expected_note}`, got {diag:?}"));
    let note_span = note.span.unwrap_or_else(|| panic!("expected note span: {diag:?}"));
    let note_start = src.find(note_needle).unwrap_or_else(|| panic!("missing `{note_needle}` in:\n{src}"));
    assert_eq!(
        note_span.start, note_start,
        "wrong note span `{}` for `{instance_needle}`: {diag:?}",
        &src[note_span.start..note_span.end]
    );
    assert!(note_span.end > note_span.start, "empty note span: {diag:?}");
}

#[test]
fn generic_vec_push_rejects_capturing_closure_values() {
    let by_var = "class P { v: i32 }\n\
                  fun push_g<T>(v: &rw Vec<T>, x: T) { v.push(x) }\n\
                  fun main() {\n\
                      val p = P(7)\n\
                      val g: () -> i32 = move (p) { -> p.v }\n\
                      var v = Vec::<() -> i32>()\n\
                      push_g(&rw v, move g)\n\
                  }\n";
    assert_stored_closure_rejected(by_var, "push_g<()->i32>", "push", "push_g(&rw v, move g)", "v.push(x)");

    let by_lit = "class P { v: i32 }\n\
                  fun push_g<T>(v: &rw Vec<T>, x: T) { v.push(x) }\n\
                  fun main() {\n\
                      val p = P(7)\n\
                      var v = Vec::<() -> i32>()\n\
                      push_g(&rw v, move (p) { -> p.v })\n\
                  }\n";
    assert_stored_closure_rejected(by_lit, "push_g<()->i32>", "push", "push_g(&rw v, move (p) { -> p.v })", "v.push(x)");
}

#[test]
fn generic_vec_set_and_index_assign_reject_closures() {
    let set_src = "class P { v: i32 }\n\
                   fun set_g<T>(v: &rw Vec<T>, i: i32, x: T) { v.set(i, x) }\n\
                   fun main() {\n\
                       val p = P(7)\n\
                       val g: () -> i32 = move (p) { -> p.v }\n\
                       var v = Vec::<() -> i32>()\n\
                       v.push({ -> 0 })\n\
                       set_g(&rw v, 0, move g)\n\
                   }\n";
    assert_stored_closure_rejected(set_src, "set_g<()->i32>", "set", "set_g(&rw v, 0, move g)", "v.set(i, x)");

    let idx_src = "class P { v: i32 }\n\
                   fun set_idx<T>(v: &rw Vec<T>, i: i32, x: T) { v[i] = move x }\n\
                   fun main() {\n\
                       val p = P(7)\n\
                       val g: () -> i32 = move (p) { -> p.v }\n\
                       var v = Vec::<() -> i32>()\n\
                       v.push({ -> 0 })\n\
                       set_idx(&rw v, 0, move g)\n\
                   }\n";
    assert_stored_closure_rejected(idx_src, "set_idx<()->i32>", "set", "set_idx(&rw v, 0, move g)", "v[i] = move x");
}

#[test]
fn generic_segvec_push_set_and_index_assign_reject_closures() {
    let push_src = "class P { v: i32 }\n\
                    fun push_s<T>(v: &rw SegVec<T>, x: T) { v.push(x) }\n\
                    fun main() {\n\
                        val p = P(7)\n\
                        val g: () -> i32 = move (p) { -> p.v }\n\
                        var v = SegVec::<() -> i32>()\n\
                        push_s(&rw v, move g)\n\
                    }\n";
    assert_stored_closure_rejected(push_src, "push_s<()->i32>", "push", "push_s(&rw v, move g)", "v.push(x)");

    let set_src = "class P { v: i32 }\n\
                   fun set_s<T>(v: &rw SegVec<T>, i: i32, x: T) { v.set(i, x) }\n\
                   fun main() {\n\
                       val p = P(7)\n\
                       val g: () -> i32 = move (p) { -> p.v }\n\
                       var v = SegVec::<() -> i32>()\n\
                       v.push({ -> 0 })\n\
                       set_s(&rw v, 0, move g)\n\
                   }\n";
    assert_stored_closure_rejected(set_src, "set_s<()->i32>", "set", "set_s(&rw v, 0, move g)", "v.set(i, x)");

    let idx_src = "class P { v: i32 }\n\
                   fun set_s_idx<T>(v: &rw SegVec<T>, i: i32, x: T) { v[i] = move x }\n\
                   fun main() {\n\
                       val p = P(7)\n\
                       val g: () -> i32 = move (p) { -> p.v }\n\
                       var v = SegVec::<() -> i32>()\n\
                       v.push({ -> 0 })\n\
                       set_s_idx(&rw v, 0, move g)\n\
                   }\n";
    assert_stored_closure_rejected(idx_src, "set_s_idx<()->i32>", "set", "set_s_idx(&rw v, 0, move g)", "v[i] = move x");
}

#[test]
fn generic_nested_helpers_and_class_methods_reject_closures() {
    let nested_src = "class P { v: i32 }\n\
                      fun inner<T>(v: &rw Vec<T>, x: T) { v.push(x) }\n\
                      fun outer<T>(v: &rw Vec<T>, x: T) { inner(&rw v, x) }\n\
                      fun main() {\n\
                          val p = P(7)\n\
                          val g: () -> i32 = move (p) { -> p.v }\n\
                          var v = Vec::<() -> i32>()\n\
                          outer(&rw v, move g)\n\
                      }\n";
    assert_stored_closure_rejected(nested_src, "inner<()->i32>", "push", "inner(&rw v, x)", "v.push(x)");

    let method_src = "class P { v: i32 }\n\
                      class Pusher<T> {\n\
                          tag: i32\n\
                          fun add(v: &rw Vec<T>, x: T) { v.push(x) }\n\
                      }\n\
                      fun main() {\n\
                          val p = P(7)\n\
                          val g: () -> i32 = move (p) { -> p.v }\n\
                          var v = Vec::<() -> i32>()\n\
                          val h: Pusher<() -> i32> = Pusher(1)\n\
                          h.add(&rw v, move g)\n\
                      }\n";
    assert_stored_closure_rejected(method_src, "Pusher.add<()->i32>", "push", "h.add(&rw v, move g)", "v.push(x)");
}

#[test]
fn generic_push_rejects_captureless_closure_erased_to_func() {
    let src = "fun push_g<T>(v: &rw Vec<T>, x: T) { v.push(x) }\n\
               fun main() {\n\
                   val f: () -> i32 = { -> 7 }\n\
                   var v = Vec::<() -> i32>()\n\
                   push_g(&rw v, f)\n\
               }\n";
    assert_stored_closure_rejected(src, "push_g<()->i32>", "push", "push_g(&rw v, f)", "v.push(x)");
}

#[test]
fn generic_push_normalizes_projection_before_checking_stored_closure() {
    // `Vec<M::Item>` is rejected by `lower_type` in source today, so build the generic HIR body
    // with a projection argument type directly and verify `substitute_type_arguments` normalizes it.
    let base = "trait Maker {\n    type Item\n}\n\
                class FnMaker { n: i32 }\n\
                impl Maker for FnMaker {\n    type Item = () -> i32\n}\n\
                fun push_g<T>(v: &rw Vec<T>, x: T) { v.push(x) }\n\
                fun main() {\n\
                    var v = Vec::<i32>()\n\
                    push_g(&rw v, 7)\n\
                }\n";
    let mut checked = check(base);
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    let mut hir = checked.hir.take().unwrap();
    let tcx = &mut checked.tcx;
    let param0 = tcx.param(crate::ty::ParamIdx(0));
    let proj = tcx.projection(param0, Some("Maker"), "Item");
    let vec_proj = tcx.vec_of(proj);
    let rw_vec_proj = tcx.ref_to_flag(vec_proj, true);
    let fn_maker = hir.impls.iter().find(|i| i.trait_name == "Maker").unwrap().self_ty;
    let push_fn = hir.functions.iter_mut().find(|f| f.name == "push_g").unwrap();
    push_fn.params[0].ty = rw_vec_proj;
    push_fn.params[1].ty = proj;
    hir::rewrite(&mut push_fn.body, &mut |ty| ty, &mut |e| {
        if let HirExprKind::Call { args, .. } = &mut e.kind {
            if args.len() == 2 {
                args[0].ty = rw_vec_proj;
                args[1].ty = proj;
            }
        }
    });
    let mut collector = Collector::new(&hir);
    let origin = *collector.by_name.get("push_g").unwrap();
    let index = collector.instances.len();
    collector.instances.push(Instance { name: "push_g<FnMaker>".to_string(), origin: "push_g".to_string(), args: vec![fn_maker] });
    collector.origins.push(origin);
    collector.spans.push(None);
    let _ = collector.specialize(tcx, index);
    let diag = collector
        .diagnostics
        .iter()
        .find(|d| d.message.contains("push_g<FnMaker>") && d.message.contains(crate::typeck::STORED_CLOSURE_ERROR))
        .unwrap_or_else(|| panic!("expected stored closure error, got {:?}", collector.diagnostics));
    let call_span = diag.span.unwrap_or_else(|| panic!("expected primary span: {diag:?}"));
    assert_eq!(call_span.start, base.find("push_g<T>").unwrap(), "expected fallback to generic definition name: {diag:?}");
    let note = diag
        .notes
        .iter()
        .find(|n| n.message == "`push` stores a closure in this generic definition")
        .unwrap_or_else(|| panic!("expected `push` note: {diag:?}"));
    let note_span = note.span.unwrap_or_else(|| panic!("expected note span: {diag:?}"));
    assert_eq!(note_span.start, base.find("v.push(x)").unwrap(), "wrong note span: {diag:?}");
}

#[test]
fn generic_push_checks_concrete_closure_captures_and_suppresses_ill_formed_redundancy() {
    let base = "fun push_g<T>(v: &rw Vec<T>, x: T) { v.push(x) }\n\
                fun main() {\n\
                    var v = Vec::<i32>()\n\
                    push_g(&rw v, 7)\n\
                }\n";
    let run_case = |instance_name: &str, vec_elem_kind: u8, arg_capturing: bool| -> Vec<Diagnostic> {
        let mut checked = check(base);
        assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
        let mut hir = checked.hir.take().unwrap();
        let tcx = &mut checked.tcx;
        let i32_ty = tcx.i32();
        let func_ty = tcx.func(vec![], i32_ty);
        let captures = if arg_capturing { vec![i32_ty] } else { vec![] };
        let closure_ty = tcx.closure(vec![], i32_ty, crate::ty::ClosureKind::Fn, arg_capturing, captures);
        let (recv_elem, arg_ty) = match vec_elem_kind {
            0 => (func_ty, closure_ty),
            _ => (closure_ty, closure_ty),
        };
        let vec_ty = tcx.vec_of(recv_elem);
        let rw_vec_ty = tcx.ref_to_flag(vec_ty, true);
        let push_fn = hir.functions.iter_mut().find(|f| f.name == "push_g").unwrap();
        let param0 = tcx.param(crate::ty::ParamIdx(0));
        let old_vec_ty = tcx.vec_of(param0);
        let old_rw_vec_ty = tcx.ref_to_flag(old_vec_ty, true);
        push_fn.params[0].ty = rw_vec_ty;
        push_fn.params[1].ty = param0;
        let unit_ty = tcx.prim(crate::hir::Prim::Unit);
        let new_callee_ty = tcx.func(vec![rw_vec_ty, param0], unit_ty);
        hir::rewrite(&mut push_fn.body, &mut |ty| {
            if ty == old_rw_vec_ty {
                rw_vec_ty
            } else if ty == old_vec_ty {
                vec_ty
            } else {
                ty
            }
        }, &mut |e| {
            if let HirExprKind::Call { callee, .. } = &mut e.kind {
                callee.ty = new_callee_ty;
            }
        });
        let mut function = hir.functions[hir.functions.iter().position(|f| f.name == "push_g").unwrap()].clone();
        function.name = instance_name.to_string();
        function.generics = Vec::new();
        let mut collector = Collector::new(&hir);
        collector.substitute_type_arguments(tcx, &mut function, &[arg_ty], None);
        collector.diagnostics
    };

    let capturing_diags = run_case("push_g<closure_cap>", 0, true);
    assert!(
        capturing_diags.iter().any(|d| d.message.contains("push_g<closure_cap>") && d.message.contains(crate::typeck::STORED_CLOSURE_ERROR)),
        "{capturing_diags:?}"
    );

    let captureless_diags = run_case("push_g<closure_empty>", 0, false);
    assert!(captureless_diags.is_empty(), "{captureless_diags:?}");

    let ill_formed_diags = run_case("push_g<vec_of_closure>", 1, true);
    assert!(ill_formed_diags.iter().any(|d| d.message.contains("`Vec` element")), "{ill_formed_diags:?}");
    assert!(
        ill_formed_diags.iter().all(|d| !d.message.contains(crate::typeck::STORED_CLOSURE_ERROR)),
        "expected no redundant stored-closure error on ill-formed Vec: {ill_formed_diags:?}"
    );
}

#[test]
fn generic_vec_helpers_keep_valid_cases_working() {
    let src = "class P { v: i32 }\n\
               class Bag<T> {\n\
                   n: i32\n\
                   fun push(x: T) {}\n\
                   fun set(i: i32, x: T) {}\n\
               }\n\
               fun push_g<T>(v: &rw Vec<T>, x: T) { v.push(x) }\n\
               fun set_g<T>(v: &rw Vec<T>, i: i32, x: T) { v.set(i, x) }\n\
               fun call_g<F: Fn() -> i32>(f: F): i32 { return f() }\n\
               fun pass_g<T>(x: T): T { return x }\n\
               fun main() {\n\
                   var vi = Vec::<i32>()\n\
                   push_g(&rw vi, 1)\n\
                   set_g(&rw vi, 0, 2)\n\
                   var vs = Vec::<String>()\n\
                   push_g(&rw vs, \"hi\")\n\
                   val p = P(3)\n\
                   val a: ArenaRef<P> = p\n\
                   var va = Vec::<ArenaRef<P>>()\n\
                   push_g(&rw va, a)\n\
                   val r: Ref<P> = p\n\
                   var vr = Vec::<Ref<P>>()\n\
                   push_g(&rw vr, r)\n\
                   var vf = Vec::<() -> i32>()\n\
                   val q = P(5)\n\
                   vf.push(move (q) { -> q.v })\n\
                   val c: () -> i32 = { -> 9 }\n\
                   val ignored = call_g({ -> 1 })\n\
                   val passed = pass_g(c)\n\
                   val bag: Bag<() -> i32> = Bag(0)\n\
                   bag.push(passed)\n\
                   bag.set(0, { -> 2 })\n\
               }\n";
    mono(src);
}

#[test]
fn generic_function_accepts_legal_closure_literal_into_named_vec() {
    let src = "fun push_lit<T>(v: &rw Vec<() -> T>, x: T) {\n\
                   val c = x\n\
                   v.push(move (c) { -> c })\n\
               }\n\
               fun main() {\n\
                   var v = Vec::<() -> i32>()\n\
                   push_lit(&rw v, 7)\n\
               }\n";
    let m = mono(src);
    assert!(names(&m).contains(&"push_lit<i32>"), "{:?}", names(&m));
}
