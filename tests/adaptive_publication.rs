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
