//! RFC 0008 planner rules P1' (`AdaptivePublication`) and P3 (scoped escape), #387. Source -> frontend -> planner.
//! The executable path stays gated: `Ref<T>` never reaches `Mode::Plan` (last test).

use bork::frontend::check;
use bork::mir::plan::{derive_memory_plan, ArenaClass, LifetimeDomain, MemoryPlan};

/// `(class, class kind, domain)` of every allocation, in source order.
fn plan_of(source: &str) -> Vec<(String, ArenaClass, LifetimeDomain)> {
    let (mono, _tcx) = mono_of(source);
    summarize(&mono.memory_plan)
}

fn summarize(plan: &MemoryPlan) -> Vec<(String, ArenaClass, LifetimeDomain)> {
    plan.allocations.iter().map(|a| (a.class_name.clone(), a.class, a.lifetime_domain)).collect()
}

fn mono_of(source: &str) -> (bork::mono::Mono, bork::ty::TyCtx) {
    let mut result = check(source);
    assert!(result.is_ok(), "frontend rejected: {:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = bork::mono::monomorphize_unchecked(&hir, &mut result.tcx, &report).unwrap();
    (mono, result.tcx)
}

fn domain_of(plan: &[(String, ArenaClass, LifetimeDomain)], class: &str) -> LifetimeDomain {
    plan.iter().find(|(c, ..)| c == class).unwrap_or_else(|| panic!("no allocation of {class}: {plan:?}")).2
}

fn class_of(plan: &[(String, ArenaClass, LifetimeDomain)], class: &str) -> ArenaClass {
    plan.iter().find(|(c, ..)| c == class).unwrap().1
}

/// Every `Node` is promoted: program-lived and dynamic (a `Back` lease needs a dynamic arena).
fn assert_published(plan: &[(String, ArenaClass, LifetimeDomain)]) {
    let nodes: Vec<_> = plan.iter().filter(|(c, ..)| c == "Node").collect();
    assert!(!nodes.is_empty(), "{plan:?}");
    for (_, class, domain) in nodes {
        assert_eq!((*class, *domain), (ArenaClass::Dynamic, LifetimeDomain::Program), "{plan:?}");
    }
}

fn is_scoped(d: LifetimeDomain) -> bool {
    matches!(d, LifetimeDomain::LexicalScope(_))
}

const NODE: &str = "class Node { id: i32 }\n";

#[test]
fn p1_adaptive_publication_promotes_even_when_ref_stays_local() {
    let plan = plan_of(&format!("{NODE}fun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n val r: Ref<Node> = a }}"));
    assert_eq!(domain_of(&plan, "Node"), LifetimeDomain::Program, "{plan:?}");
}

#[test]
fn p1_converting_back_to_arena_ref_does_not_demote() {
    let plan = plan_of(&format!(
        "{NODE}fun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n val r: Ref<Node> = a\n val back: ArenaRef<Node> = r }}"
    ));
    assert_eq!(domain_of(&plan, "Node"), LifetimeDomain::Program, "{plan:?}");
}

#[test]
fn plain_arena_ref_with_proven_confinement_stays_scoped() {
    let plan = plan_of(&format!("{NODE}fun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n }}"));
    assert!(is_scoped(domain_of(&plan, "Node")), "{plan:?}");
}

#[test]
fn p1_publication_through_field_and_closure_capture() {
    let field = plan_of(&format!(
        "{NODE}class H {{ r: Ref<Node> }}\nfun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n val h = H(a) }}"
    ));
    assert_eq!(domain_of(&field, "Node"), LifetimeDomain::Program, "{field:?}");
    let closure = plan_of(&format!(
        "{NODE}fun main() {{ val m = Node(2)\n val b: ArenaRef<Node> = m\n val r: Ref<Node> = b\n val f = move (r) {{ -> if val n = r {{ n.id }} else {{ 0 }} }} }}"
    ));
    assert_eq!(domain_of(&closure, "Node"), LifetimeDomain::Program, "{closure:?}");
}

#[test]
fn p3_ref_into_inner_scope_object_held_by_outer_owner_is_program() {
    let src = format!(
        "{NODE}class Holder {{ r: ArenaRef<Node> }}\nfun main() {{ val n0 = Node(0)\n var h = Holder(n0)\n {{ val inner = Node(1)\n h = Holder(inner) }} }}"
    );
    let plan = plan_of(&src);
    let inner = plan.iter().filter(|(c, ..)| c == "Node").map(|(.., d)| *d).collect::<Vec<_>>();
    assert!(inner.contains(&LifetimeDomain::Program), "inner Node must leave its scope: {plan:?}");
}

#[test]
fn p3_sibling_scopes_do_not_promote_each_other() {
    let src = format!("{NODE}fun main() {{ {{ val a = Node(1)\n val x: ArenaRef<Node> = a }}\n {{ val b = Node(2)\n val y: ArenaRef<Node> = b }} }}");
    let plan = plan_of(&src);
    assert!(plan.iter().filter(|(c, ..)| c == "Node").all(|(.., d)| is_scoped(*d)), "{plan:?}");
}

#[test]
fn plan_does_not_depend_on_body_order() {
    let src = format!(
        "{NODE}fun a(): i32 {{ val n = Node(1)\n val x: ArenaRef<Node> = n\n val r: Ref<Node> = x\n return 0 }}\nfun b(): i32 {{ val m = Node(2)\n val y: ArenaRef<Node> = m\n return 0 }}\nfun main() {{ a()\n b() }}"
    );
    let (mono, tcx) = mono_of(&src);
    let mut bodies = bork::mir::build::build_program_for_planner(&mono, &tcx).unwrap();
    let forward = derive_memory_plan(&bodies, &tcx);
    bodies.reverse();
    let reversed = derive_memory_plan(&bodies, &tcx);
    assert_eq!(forward, reversed);
}

#[test]
fn executable_path_still_rejects_adaptive_ref() {
    let (mono, tcx) = mono_of(&format!("{NODE}fun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n val r: Ref<Node> = a }}"));
    let err = bork::mir::build::build_program(&mono, &tcx).unwrap_err();
    assert!(format!("{err:?}").contains("AdaptiveRef"), "{err:?}");
}

#[test]
fn p1_nested_field_projection_keeps_provenance() {
    let plan = plan_of(&format!(
        "{NODE}class Inner {{ r: ArenaRef<Node> }}\nclass Outer {{ inner: Inner }}\nfun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n val h = Outer(Inner(a))\n val other = Node(2)\n val back: ArenaRef<Node> = h.inner.r\n val r: Ref<Node> = back }}"
    ));
    // Exactly the projected `Node` is published; the unrelated one keeps its scope (no unknown-provenance fallback fired).
    let nodes: Vec<_> = plan.iter().filter(|(c, ..)| c == "Node").map(|(.., d)| *d).collect();
    assert_eq!(nodes.iter().filter(|d| **d == LifetimeDomain::Program).count(), 1, "{plan:?}");
    assert_eq!(nodes.iter().filter(|d| is_scoped(**d)).count(), 1, "{plan:?}");
}

#[test]
fn p1_enum_payload_vec_and_generic_instance() {
    let en = plan_of(&format!(
        "{NODE}enum E {{ A(r: ArenaRef<Node>), B }}\nfun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n val e = E.A(a)\n val r: Ref<Node> = a }}"
    ));
    assert_published(&en);
    let vec = plan_of(&format!(
        "{NODE}fun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n var v = Vec::<ArenaRef<Node>>()\n v.push(a)\n val r: Ref<Node> = v[0] }}"
    ));
    assert_published(&vec);
    let generic = plan_of(&format!(
        "{NODE}fun id<T>(x: T): T {{ return x }}\nfun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n val r: Ref<Node> = id(a) }}"
    ));
    assert_published(&generic);
}

#[test]
fn p1_segvec_element_keeps_provenance() {
    let plan = plan_of(&format!(
        "{NODE}fun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n var v = SegVec::<ArenaRef<Node>>()\n v.push(a)\n val r: Ref<Node> = v[0] }}"
    ));
    assert_published(&plan);
}

#[test]
fn p1_unknown_provenance_promotes_the_target_class() {
    // The `Ref` comes from a parameter: nothing in `main` shows which `Node` it reaches, so every `Node` is published.
    let plan = plan_of(&format!(
        "{NODE}fun keep(r: Ref<Node>): i32 {{ return 0 }}\nfun main() {{ val n = Node(1)\n keep(None) }}"
    ));
    assert_published(&plan);
}

#[test]
fn proven_empty_ref_does_not_promote() {
    let plan = plan_of(&format!("{NODE}fun main() {{ val n = Node(1)\n val r: Ref<Node> = None }}"));
    assert!(is_scoped(domain_of(&plan, "Node")), "{plan:?}");
}

#[test]
fn p1_direct_adaptive_creation() {
    let plan = plan_of(&format!("{NODE}fun main() {{ val r: Ref<Node> = Node(1) }}"));
    assert_published(&plan);
}

#[test]
fn p1_closure_capture_propagates_a_later_publication() {
    // The closure captures `a` while `n` is still scoped; the publication comes after the capture.
    let plan = plan_of(&format!(
        "{NODE}fun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n val f = {{ -> if val x = a {{ x.id }} else {{ 0 }} }}\n val r: Ref<Node> = a }}"
    ));
    assert_published(&plan);
}

#[test]
fn p3_cascades_through_an_owner_promoted_later() {
    // `inner` is held by `h1`, which is stored in `h2`; publishing `h2`'s object promotes the chain.
    let plan = plan_of(&format!(
        "{NODE}class Holder {{ r: ArenaRef<Node> }}\nfun main() {{ val n0 = Node(0)\n var h = Holder(n0)\n {{ val inner = Node(1)\n h = Holder(inner) }}\n val keep: Ref<Node> = h.r }}"
    ));
    assert!(plan.iter().filter(|(c, ..)| c == "Node").all(|(.., d)| *d == LifetimeDomain::Program), "{plan:?}");
}

#[test]
fn p3_nested_scopes_and_loop_iterations() {
    let nested = plan_of(&format!(
        "{NODE}class Holder {{ r: ArenaRef<Node> }}\nfun main() {{ val n0 = Node(0)\n var h = Holder(n0)\n {{ {{ val inner = Node(1)\n h = Holder(inner) }} }} }}"
    ));
    assert!(nested.iter().any(|(c, _, d)| c == "Node" && *d == LifetimeDomain::Program), "{nested:?}");
    let looped = plan_of(&format!(
        "{NODE}class Holder {{ r: ArenaRef<Node> }}\nfun main() {{ val n0 = Node(0)\n var h = Holder(n0)\n var i = 0\n while (i < 3) {{ val inner = Node(i)\n h = Holder(inner)\n i = i + 1 }} }}"
    ));
    assert!(looped.iter().any(|(c, _, d)| c == "Node" && *d == LifetimeDomain::Program), "{looped:?}");
    let confined = plan_of(&format!(
        "{NODE}fun main() {{ var i = 0\n while (i < 3) {{ val inner = Node(i)\n val a: ArenaRef<Node> = inner\n i = i + 1 }} }}"
    ));
    assert!(is_scoped(domain_of(&confined, "Node")), "{confined:?}");
    let _ = class_of(&confined, "Node");
}
