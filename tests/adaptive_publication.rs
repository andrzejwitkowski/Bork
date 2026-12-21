//! RFC 0008 planner rules P1' (`AdaptivePublication`) and P3 (scoped escape), #387. Source -> frontend -> planner.
//! Since #450 the executable path accepts adaptive `Ref<T>` too: `executable_path_accepts_adaptive_ref` pins the public build.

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
fn executable_path_accepts_adaptive_ref() {
    let (mono, tcx) = mono_of(&format!("{NODE}fun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n val r: Ref<Node> = a }}"));
    let bodies = bork::mir::build::build_program(&mono, &tcx).expect("the executable build lowers adaptive Ref<T>");
    let main = bodies.iter().find(|b| b.name == "main").expect("main");
    let text = bork::mir::print::print_body(main, &tcx);
    assert!(text.contains("ref_rehome_adaptive owner=current"), "widen must rehome with the destination's kind:\n{text}");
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

type Plan = Vec<(String, ArenaClass, LifetimeDomain)>;

/// The whole plan as `class:Domain` strings in source order, so a test names every allocation, not "at least one".
fn shape(plan: &Plan) -> Vec<String> {
    plan.iter()
        .map(|(c, class, d)| {
            let class = if *class == ArenaClass::Dynamic { "dyn" } else { "lex" };
            let d = if is_scoped(*d) { "scoped" } else { "program" };
            format!("{c}:{class}:{d}")
        })
        .collect()
}

#[test]
fn p1_projected_object_read_publishes_the_field_object_not_its_holder() {
    let plan = plan_of(&format!(
        "{NODE}class Holder {{ node: Node }}\nfun main() {{ val h = Holder(Node(1))\n val r: Ref<Node> = h.node }}"
    ));
    // Only the `Node` is published; `Holder` keeps its scope.
    assert_eq!(shape(&plan), ["Holder:lex:scoped", "Node:dyn:program"], "{plan:?}");
}

#[test]
fn p1_known_alternative_joined_with_unknown_stays_unresolved() {
    // `r` is `a` on one path and a call result on the other: the known origin must not hide the unknown one.
    let plan = plan_of(&format!(
        "{NODE}fun other(): ArenaRef<Node> {{ return Node(9) }}\nfun main() {{ val n = Node(1)\n val m = Node(2)\n val a: ArenaRef<Node> = n\n var x: ArenaRef<Node> = a\n if (n.id > 0) {{ x = other() }}\n val r: Ref<Node> = x }}"
    ));
    assert!(plan.iter().filter(|(c, ..)| c == "Node").all(|(.., d)| *d == LifetimeDomain::Program), "{plan:?}");
}

#[test]
fn p1_none_plus_unresolved_definition_is_not_proven_empty() {
    let plan = plan_of(&format!(
        "{NODE}fun other(): ArenaRef<Node> {{ return Node(9) }}\nfun main() {{ val n = Node(1)\n var x: ArenaRef<Node> = None\n if (n.id > 0) {{ x = other() }}\n val r: Ref<Node> = x }}"
    ));
    assert!(plan.iter().filter(|(c, ..)| c == "Node").all(|(.., d)| *d == LifetimeDomain::Program), "{plan:?}");
}

#[test]
fn p1_reads_the_enum_payload_before_publishing() {
    let plan = plan_of(&format!(
        "{NODE}enum E {{ A(r: ArenaRef<Node>), B }}\nfun main() {{ val n = Node(1)\n val m = Node(2)\n val a: ArenaRef<Node> = n\n val e = E.A(a)\n val z: i32 = when e {{ A(x) => {{ val r: Ref<Node> = x\n 1 }}\n B => {{ 0 }} }} }}"
    ));
    // The payload read reaches `n` exactly; `m` is not published.
    let nodes: Vec<_> = plan.iter().filter(|(c, ..)| c == "Node").map(|(.., d)| *d).collect();
    assert_eq!(nodes.iter().map(|d| is_scoped(*d)).collect::<Vec<_>>(), [false, true], "{plan:?}");
}

#[test]
fn p1_publication_inside_the_closure_through_the_captured_value() {
    let plan = plan_of(&format!(
        "{NODE}fun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n val f = {{ -> val r: Ref<Node> = a\n 0 }} }}"
    ));
    assert_published(&plan);
}

#[test]
fn p1_vec_element_published_without_any_call_argument_escape() {
    // Nothing is pushed into a call: the only publication is the adaptive conversion of the element read.
    let plan = plan_of(&format!(
        "{NODE}fun main() {{ val n = Node(1)\n val m = Node(2)\n val a: ArenaRef<Node> = n\n val b: ArenaRef<Node> = m\n val xs = [a]\n val r: Ref<Node> = xs[0] }}"
    ));
    assert_eq!(shape(&plan), ["Node:dyn:program", "Node:dyn:scoped"], "{plan:?}");
}

#[test]
fn p3_a_to_b_to_c_cascade_when_only_a_is_published() {
    let src = |publish: &str| {
        format!(
            "class C {{ id: i32 }}\nclass B {{ c: ArenaRef<C> }}\nclass A {{ b: ArenaRef<B> }}\nclass D {{ id: i32 }}\nfun main() {{ val c = C(1)\n val b = B(c)\n val a = A(b)\n val d = D(4)\n {publish} }}"
        )
    };
    let control = plan_of(&src(""));
    assert!(control.iter().all(|(.., d)| is_scoped(*d)), "no publication: nothing is promoted: {control:?}");
    let published = plan_of(&src("val ra: ArenaRef<A> = a\n val r: Ref<A> = ra"));
    let by_class = |c: &str| domain_of(&published, c);
    assert_eq!(by_class("A"), LifetimeDomain::Program, "{published:?}");
    assert_eq!(by_class("B"), LifetimeDomain::Program, "{published:?}");
    assert_eq!(by_class("C"), LifetimeDomain::Program, "{published:?}");
    assert!(is_scoped(by_class("D")), "{published:?}");
}

#[test]
fn p1_one_owner_known_and_one_unresolved_field_is_unresolved() {
    // `h` is one of two holders: `h1.r` was stored with `a`, `h2.r` came from a call. A read through the joined
    // local must not be taken as complete just because `h1` is known.
    let plan = plan_of(&format!(
        "{NODE}class H {{ r: ArenaRef<Node> }}\nfun other(): ArenaRef<Node> {{ return Node(9) }}\nfun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n val h1 = H(a)\n val h2 = H(other())\n var h = move h1\n if (n.id > 0) {{ h = move h2 }}\n val r: Ref<Node> = h.r }}"
    ));
    assert!(
        plan.iter()
            .filter(|(c, ..)| c == "Node")
            .all(|(.., d)| *d == LifetimeDomain::Program),
        "{plan:?}"
    );
}

#[test]
fn p1_store_through_one_alias_read_through_another() {
    let plan = plan_of(&format!(
        "{NODE}class H {{ r: ArenaRef<Node> }}\nfun main() {{ val n = Node(1)\n val m = Node(2)\n val a: ArenaRef<Node> = n\n val b: ArenaRef<Node> = m\n val h = H(a)\n val alias = h\n val back: ArenaRef<Node> = alias.r\n val r: Ref<Node> = back }}"
    ));
    // Exactly the stored `Node` is published; the unrelated one keeps its scope.
    let nodes: Vec<_> = plan
        .iter()
        .filter(|(c, ..)| c == "Node")
        .map(|(.., d)| is_scoped(*d))
        .collect();
    assert_eq!(nodes, [false, true], "{plan:?}");
}

#[test]
fn p1_observation_then_adaptive_publication_follows_the_observed_ref() {
    let decl = format!(
        "{NODE}class H {{ r: ArenaRef<Node> }}\nfun other(): ArenaRef<H> {{ return H(Node(9)) }}\n"
    );
    // `x` is a call result: observing it and publishing what the observed object holds must publish every Node.
    let unresolved = plan_of(&format!(
        "{decl}fun main() {{ val n = Node(1)\n val x = other()\n if val o = x {{ val r: Ref<Node> = o.r }} }}"
    ));
    assert!(
        unresolved
            .iter()
            .filter(|(c, ..)| c == "Node")
            .all(|(.., d)| *d == LifetimeDomain::Program),
        "{unresolved:?}"
    );
    // Known source: exactly the stored target is published.
    let known = plan_of(&format!(
        "{NODE}class H {{ r: ArenaRef<Node> }}\nfun main() {{ val n = Node(1)\n val m = Node(2)\n val h = H(n)\n val x: ArenaRef<H> = h\n if val o = x {{ val r: Ref<Node> = o.r }} }}"
    ));
    let nodes: Vec<_> = known
        .iter()
        .filter(|(c, ..)| c == "Node")
        .map(|(.., d)| is_scoped(*d))
        .collect();
    assert_eq!(nodes, [false, true], "{known:?}");
}

#[test]
fn p1_observation_of_a_joined_ref_keeps_the_unresolved_alternative() {
    // `x` is `h` on one path and a call result on the other, so it has a known origin AND an unresolved one.
    // The observed object `o` must inherit both: with only the known `H`, `m` would stay scoped.
    let plan = plan_of(&format!(
        "{NODE}class H {{ r: ArenaRef<Node> }}\nfun other(): ArenaRef<H> {{ return H(Node(9)) }}\nfun main() {{ val n = Node(1)\n val m = Node(2)\n val h = H(n)\n var x: ArenaRef<H> = h\n if (n.id > 0) {{ x = other() }}\n if val o = x {{ val r: Ref<Node> = o.r }} }}"
    ));
    assert!(
        plan.iter()
            .filter(|(c, ..)| c == "Node")
            .all(|(.., d)| *d == LifetimeDomain::Program),
        "{plan:?}"
    );
}

#[test]
fn p1_field_stored_through_an_alias_is_unresolved_for_the_other_owner() {
    // Two owners reach `r`: `h1` (known) and `h2` (its field was overwritten through the alias `al` with a call result).
    // The read is through the joined local, whose origins are both holders: the union of targets is not complete.
    let plan = plan_of(&format!(
        "{NODE}class H {{ r: ArenaRef<Node> }}\nfun other(): ArenaRef<Node> {{ return Node(9) }}\nfun main() {{ val n = Node(1)\n val m = Node(2)\n val a: ArenaRef<Node> = n\n val h1 = H(a)\n val h2 = H(a)\n val al = h2\n al.r = other()\n var h = move h1\n if (n.id > 0) {{ h = move h2 }}\n val r: Ref<Node> = h.r }}"
    ));
    assert!(
        plan.iter()
            .filter(|(c, ..)| c == "Node")
            .all(|(.., d)| *d == LifetimeDomain::Program),
        "{plan:?}"
    );
}

#[test]
fn p1_nested_path_with_one_known_and_one_unresolved_outer_owner() {
    // `o` is `o1` (nested `Inner` known) or a call result (no nested object known): the walk through `o.inner` must
    // stay incomplete, so the unrelated `m` is published too.
    let plan = plan_of(&format!(
        "{NODE}class Inner {{ r: ArenaRef<Node> }}\nclass Outer {{ inner: Inner }}\nfun other(): Outer {{ return Outer(Inner(Node(9))) }}\nfun main() {{ val n = Node(1)\n val m = Node(2)\n val a: ArenaRef<Node> = n\n val o1 = Outer(Inner(a))\n var o = move o1\n if (n.id > 0) {{ o = other() }}\n val back: ArenaRef<Node> = o.inner.r\n val r: Ref<Node> = back }}"
    ));
    assert!(plan.iter().filter(|(c, ..)| c == "Node").all(|(.., d)| *d == LifetimeDomain::Program), "{plan:?}");
}

#[test]
fn p1_object_field_overwritten_through_an_alias_then_published_through_another() {
    // An ordinary object field (written by `Assign`, not `RefOp::Store`): `al.node` gets a call result, `h.node` is read
    // through the other alias. The read is unresolved, so the unrelated `m` is published as well.
    let plan = plan_of(&format!(
        "{NODE}class Holder {{ node: Node }}\nfun other(): Node {{ return Node(9) }}\nfun main() {{ val m = Node(2)\n val h = Holder(Node(1))\n val al = h\n al.node = other()\n val r: Ref<Node> = h.node }}"
    ));
    assert!(plan.iter().filter(|(c, ..)| c == "Node").all(|(.., d)| *d == LifetimeDomain::Program), "{plan:?}");
}

#[test]
fn p1_known_nested_object_in_another_field_is_not_evidence_for_this_field() {
    // `a` is known, `b` was never given a known nested object (call result): reading `h.b` must stay unresolved.
    let plan = plan_of(&format!(
        "{NODE}class Holder {{ a: Node\n b: Node }}\nfun other(): Node {{ return Node(9) }}\nfun main() {{ val m = Node(2)\n val h = Holder(Node(1), other())\n val r: Ref<Node> = h.b }}"
    ));
    assert!(plan.iter().filter(|(c, ..)| c == "Node").all(|(.., d)| *d == LifetimeDomain::Program), "{plan:?}");
}

#[test]
fn p1_projection_reads_only_the_requested_field() {
    let plan = plan_of(&format!(
        "{NODE}class Holder {{ a: Node\n b: Node }}\nfun main() {{ val h = Holder(Node(1), Node(2))\n val r: Ref<Node> = h.b }}"
    ));
    let nodes: Vec<_> = plan.iter().filter(|(c, ..)| c == "Node").map(|(.., d)| is_scoped(*d)).collect();
    assert_eq!(nodes, [true, false], "{plan:?}");
}

// --- #418: a lease owned by the caller's sink is not confinement (`Owner::Returned`) ---

#[test]
fn p3_returned_owner_promotes_a_body_local_dynamic_target() {
    // `n` is leased by `ArenaRef` (dynamic) and by the returned `H`, whose arena is the caller's sink.
    let plan = plan_of(&format!(
        "{NODE}class H {{ r: ArenaRef<Node> }}\nfun make(): H {{ val n = Node(1)\n return H(n) }}\nfun main() {{ val h = make() }}"
    ));
    assert_eq!(domain_of(&plan, "Node"), LifetimeDomain::Program, "{plan:?}");
}

#[test]
fn p3_returned_owner_leaves_an_unleased_local_lexical() {
    // Negative control: nothing of `make` reaches the sink, so `n` stays scoped.
    let plan = plan_of(&format!("{NODE}fun make(): i32 {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n return n.id }}\nfun main() {{ val x = make() }}"));
    assert!(is_scoped(domain_of(&plan, "Node")), "{plan:?}");
}

#[test]
fn p3_returned_closure_env_promotes_its_dynamic_capture_but_a_lexical_copy_stays() {
    let captured = plan_of(&format!(
        "{NODE}fun mk(): () -> i32 {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n return move (a) {{ -> if val x = a {{ x.id }} else {{ 0 }} }} }}\nfun main() {{ val f = mk() }}"
    ));
    assert_eq!(domain_of(&captured, "Node"), LifetimeDomain::Program, "{captured:?}");
    // Negative control: the closure captures a plain value, no object, so no hidden root exists.
    let value = plan_of(&format!("{NODE}fun mk(): () -> i32 {{ val n = Node(1)\n val k = n.id\n return move (k) {{ -> k }} }}\nfun main() {{ val f = mk() }}"));
    assert!(is_scoped(domain_of(&value, "Node")), "{value:?}");
}

// --- #418: a by-value copy roots the objects held by enum payloads, not just its own slot ---

#[test]
fn p3_returned_enum_copy_roots_its_payload_object() {
    let plan = plan_of(&format!(
        "{NODE}enum E {{ A(r: ArenaRef<Node>), B }}\nfun mk(): E {{ val n = Node(1)\n val e = E.A(n)\n return e }}\nfun main() {{ val e = mk() }}"
    ));
    assert_eq!(domain_of(&plan, "Node"), LifetimeDomain::Program, "{plan:?}");
}

#[test]
fn p3_enum_copy_without_object_payload_leaves_the_object_scoped() {
    let plan = plan_of(&format!(
        "{NODE}enum E {{ A(v: i32), B }}\nfun mk(): E {{ val n = Node(1)\n val e = E.A(n.id)\n return e }}\nfun main() {{ val e = mk() }}"
    ));
    assert!(is_scoped(domain_of(&plan, "Node")), "{plan:?}");
}

// --- #418 phase 3: callee summaries (parametric, least fixed point inside `converge`) ---

fn nodes(plan: &[(String, ArenaClass, LifetimeDomain)]) -> Vec<LifetimeDomain> {
    plan.iter().filter(|(c, ..)| c == "Node").map(|(_, _, d)| *d).collect()
}

/// `stash` hides a closure holding `n` in a vector (an escape of parameter 0 only); `m` is merely read.
const STASH: &str = "fun stash(n: Node, m: Node) { var v = Vec::<() -> i32>()\n v.push(move (n) { -> n.id })\n val x = m.id }\n";

fn pair_main(call: &str) -> String {
    format!("fun main() {{ val a = Node(1)\n val b = Node(2)\n {call} }}\n")
}

fn escaped_then_scoped(plan: &[(String, ArenaClass, LifetimeDomain)]) {
    let d = nodes(plan);
    assert_eq!((d[0], is_scoped(d[1])), (LifetimeDomain::Program, true), "{plan:?}");
}

#[test]
fn s3_a_callee_that_only_reads_its_argument_keeps_it_scoped() {
    let plan = plan_of(&format!("{NODE}fun read(n: Node): i32 {{ return n.id }}\nfun main() {{ val n = Node(1)\n val x = read(n) }}"));
    assert_eq!(nodes(&plan).len(), 1, "{plan:?}");
    assert!(is_scoped(domain_of(&plan, "Node")), "{plan:?}");
}

#[test]
fn s3_direct_recursion_reaches_a_fixed_point_without_unknown() {
    let plan = plan_of(&format!(
        "{NODE}fun walk(n: Node, k: i32): i32 {{ if (k > 0) {{ return walk(n, k - 1) }}\n return n.id }}\nfun main() {{ val n = Node(1)\n val x = walk(n, 3) }}"
    ));
    assert!(is_scoped(domain_of(&plan, "Node")), "{plan:?}");
}

#[test]
fn s3_direct_recursion_still_propagates_an_escape() {
    let plan = plan_of(&format!(
        "{NODE}fun rec(n: Node, m: Node, k: i32) {{ if (k > 0) {{ rec(n, m, k - 1) }} else {{ var v = Vec::<() -> i32>()\n v.push(move (n) {{ -> n.id }}) }} }}\n{}",
        pair_main("rec(a, b, 2)")
    ));
    escaped_then_scoped(&plan);
}

#[test]
fn s3_mutual_recursion_reaches_a_fixed_point_without_unknown() {
    let plan = plan_of(&format!(
        "{NODE}fun ping(n: Node, k: i32): i32 {{ if (k > 0) {{ return pong(n, k - 1) }}\n return n.id }}\nfun pong(n: Node, k: i32): i32 {{ return ping(n, k) }}\nfun main() {{ val n = Node(1)\n val x = ping(n, 3) }}"
    ));
    assert!(is_scoped(domain_of(&plan, "Node")), "{plan:?}");
}

#[test]
fn s3_mutual_recursion_still_propagates_an_escape() {
    let plan = plan_of(&format!(
        "{NODE}fun ping(n: Node, m: Node, k: i32) {{ pong(n, m, k) }}\n\
         fun pong(n: Node, m: Node, k: i32) {{ if (k > 0) {{ ping(n, m, k - 1) }} else {{ var v = Vec::<() -> i32>()\n v.push(move (n) {{ -> n.id }}) }} }}\n{}",
        pair_main("ping(a, b, 2)")
    ));
    escaped_then_scoped(&plan);
}

#[test]
fn s3_publication_propagates_through_two_callee_levels() {
    let src = |inner: &str| format!("{NODE}{STASH}fun relay(n: Node, m: Node) {{ {inner} }}\n{}", pair_main("relay(a, b)"));
    escaped_then_scoped(&plan_of(&src("stash(n, m)")));
    // Negative control: the same chain without the escape leaves both scoped.
    let plain = nodes(&plan_of(&src("val x = m.id")));
    assert!(plain.iter().all(|d| is_scoped(*d)), "{plain:?}");
}

#[test]
fn s3_call_sites_and_parameters_of_one_callee_are_kept_apart() {
    let plan = plan_of(&format!(
        "{NODE}{STASH}fun main() {{ val a = Node(1)\n val b = Node(2)\n val c = Node(3)\n val d = Node(4)\n stash(a, b)\n stash(c, d) }}"
    ));
    let d = nodes(&plan);
    assert_eq!(d.len(), 4, "{plan:?}");
    assert_eq!((d[0], is_scoped(d[1]), d[2], is_scoped(d[3])), (LifetimeDomain::Program, true, LifetimeDomain::Program, true), "{plan:?}");
}

#[test]
fn s3_an_indirect_call_keeps_the_conservative_rule() {
    let plan = plan_of(&format!(
        "{NODE}fun apply<F: Fn(Node) -> i32>(f: F, n: Node): i32 {{ return f(n) }}\nfun main() {{ val n = Node(1)\n val x = apply({{ m -> m.id }}, n) }}"
    ));
    assert_eq!(domain_of(&plan, "Node"), LifetimeDomain::Program, "{plan:?}");
}

#[test]
fn s3_an_argument_returned_through_a_call_is_program_lived_only_when_the_caller_returns_it() {
    let wrap = format!("{NODE}class B {{ n: Node }}\nfun wrap(n: Node): B {{ return B(n) }}\n");
    // The caller keeps the wrapper to itself: the node it passed in stays in its scope.
    let kept = plan_of(&format!("{wrap}fun main() {{ val n = Node(1)\n val b = wrap(n) }}"));
    assert!(is_scoped(domain_of(&kept, "Node")), "{kept:?}");
    // The caller returns it: the builder never hoists through a call, so the node must outlive the caller.
    let returned = plan_of(&format!("{wrap}fun outer(): B {{ val n = Node(1)\n return wrap(n) }}\nfun main() {{ val b = outer() }}"));
    assert_eq!(domain_of(&returned, "Node"), LifetimeDomain::Program, "{returned:?}");
}

#[test]
fn s3_a_callee_allocation_handed_on_through_the_result_sink_stays_scoped() {
    // `outer` returns what `make` allocated: the call passes `outer`'s own result sink down, and lowering allocates the
    // returned construct there, so the instance lives where `outer`'s caller wants it. Other call sites are judged alone.
    let plan = plan_of(&format!(
        "{NODE}fun make(): Node {{ return Node(1) }}\nfun outer(): Node {{ return make() }}\nfun inner(): i32 {{ val m = make()\n return m.id }}\nfun main() {{ val a = outer()\n val b = inner() }}"
    ));
    assert_eq!(nodes(&plan).len(), 1, "{plan:?}");
    assert!(is_scoped(domain_of(&plan, "Node")), "{plan:?}");
}

#[test]
fn s3_a_class_returned_out_of_a_loop_keeps_the_result_sink() {
    // `call_result_sink` keeps the result sink for a class a loop may return (it cannot be copied out whole).
    let plan = plan_of(&format!(
        "{NODE}fun make(): Node {{ return Node(1) }}\nfun outer(): Node {{ var i = 0\n while (true) {{ val m = make()\n if (i == 2) {{ return m }}\n i = i + 1 }}\n return make() }}\nfun main() {{ val a = outer() }}"
    ));
    assert!(is_scoped(domain_of(&plan, "Node")), "{plan:?}");
}

#[test]
fn s3_a_value_copied_out_of_a_loop_is_the_copy_not_the_call_result() {
    // `return e` of a call result bound in a loop copies a ref-holding enum into the sink (`materialize_returned_local`):
    // the planner follows the copy (what it holds), so the slot the call made is not the returned value.
    let plan = plan_of(&format!(
        "{NODE}enum E {{ A(r: ArenaRef<Node>), B }}\nfun mk(r: ArenaRef<Node>): E {{ return E.A(r) }}\nfun outer(r: ArenaRef<Node>): E {{ var i = 0\n while (true) {{ val e = mk(r)\n if (i == 2) {{ return e }}\n i = i + 1 }}\n return E.B }}\nfun main() {{ val n = Node(1)\n val r: ArenaRef<Node> = n\n val e = outer(r) }}"
    ));
    let slot = plan.iter().find(|(c, ..)| c == "E").expect("an E slot is allocated");
    assert!(is_scoped(slot.2), "{plan:?}");
}

#[test]
fn s3_a_callee_allocation_that_never_leaves_its_caller_stays_scoped() {
    let plan = plan_of(&format!("{NODE}fun make(): Node {{ return Node(1) }}\nfun inner(): i32 {{ val m = make()\n return m.id }}\nfun main() {{ val b = inner() }}"));
    assert!(is_scoped(domain_of(&plan, "Node")), "{plan:?}");
}

#[test]
fn s3_plan_does_not_depend_on_function_order() {
    let relay = "fun relay(n: Node, m: Node) { stash(n, m) }\n";
    let main = pair_main("relay(a, b)");
    let first = plan_of(&format!("{NODE}{STASH}{relay}{main}"));
    let second = plan_of(&format!("{NODE}{main}{relay}{STASH}"));
    let kinds = |p: &[(String, ArenaClass, LifetimeDomain)]| nodes(p).iter().map(|d| is_scoped(*d)).collect::<Vec<_>>();
    assert_eq!(kinds(&first), kinds(&second), "{first:?} vs {second:?}");
    escaped_then_scoped(&first);
    escaped_then_scoped(&second);
}

// --- #418 hidden roots: a by-value copy roots the payload objects of what it copies, not the copied slot ---

#[test]
fn hidden_roots_a_closure_copy_of_a_nullable_promotes_the_payload_not_the_slot() {
    // `move (n)` copies the `Node?` into the closure environment, which roots the payload `Node`'s arena. The
    // closure is pushed into a vector that is promoted out of the block: the `Node` outlives the block. The copied
    // slot itself is not referenced by the copy and stays in its scope.
    let plan = plan_of(&format!(
        "{NODE}fun main(): i32 {{ var outer = Vec::<() -> i32>()\n {{ var inner = Vec::<() -> i32>()\n val n: Node? = Some(Node(7))\n inner.push(move (n) {{ -> if val x = n {{ x.id }} else {{ 0 }} }})\n outer = promote inner }}\n val f = outer.get(0)\n return f() }}"
    ));
    assert_eq!(domain_of(&plan, "Node"), LifetimeDomain::Program, "{plan:?}");
    let slot = plan.iter().find(|(c, ..)| c == "Option<Node>").expect("the nullable slot is allocated");
    assert!(is_scoped(slot.2), "{plan:?}");
}

#[test]
fn hidden_roots_a_closure_copy_that_stays_local_promotes_nothing() {
    // Negative control: the same closure, called in the block it was made in.
    let plan = plan_of(&format!(
        "{NODE}fun main(): i32 {{ val n: Node? = Some(Node(7))\n val f = move (n) {{ -> if val x = n {{ x.id }} else {{ 0 }} }}\n return f() }}"
    ));
    assert!(is_scoped(domain_of(&plan, "Node")), "{plan:?}");
}

// --- #418 logical lease-owner constraints: a callee that stores one argument into another ---

#[test]
fn s3_a_callee_storing_an_argument_into_another_keeps_both_in_the_shared_scope() {
    let plan = plan_of(&format!(
        "{NODE}class Holder {{ n: Node }}\nfun fill(h: &rw Holder, n: Node) {{ h.n = move n }}\nfun main() {{ var h = Holder(Node(0))\n val n = Node(7)\n fill(&rw h, move n) }}"
    ));
    assert!(nodes(&plan).iter().all(|d| is_scoped(*d)), "{plan:?}");
}

// --- #418 hidden roots, one test per distinct copy path (each fails when only that path's rule is removed) ---

fn count_scoped(plan: &[(String, ArenaClass, LifetimeDomain)], class: &str) -> (usize, usize) {
    let all: Vec<_> = plan.iter().filter(|(c, ..)| c == class).collect();
    (all.iter().filter(|(_, _, d)| is_scoped(*d)).count(), all.len())
}

#[test]
fn hidden_roots_vec_copy_path_closure_holds_a_copy_not_the_vec() {
    // `copy_vec_into`: the closure environment gets its own `Vec`; the source vector is not referenced and stays scoped.
    let plan = plan_of(
        "fun main(): i32 { var outer = Vec::<() -> i32>()\n {\n var inner = Vec::<() -> i32>()\n var v = Vec::<i32>()\n v.push(1)\n inner.push(move (v) { -> v.len() })\n outer = promote inner }\n val f = outer.get(0)\n return f() }",
    );
    let (scoped, all) = count_scoped(&plan, "Vec<i32>");
    assert_eq!((scoped, all), (1, 1), "{plan:?}");
}

#[test]
fn hidden_roots_vec_copy_path_negative_control_object_payload_is_rooted() {
    // A copied `Vec` of references roots what the references point to: the node is promoted, the vector is not.
    let plan = plan_of(&format!(
        "{NODE}fun main(): i32 {{ var outer = Vec::<() -> i32>()\n {{\n var inner = Vec::<() -> i32>()\n val n = Node(5)\n val r: ArenaRef<Node> = n\n var v = Vec::<ArenaRef<Node>>()\n v.push(r)\n inner.push(move (v) {{ -> v.len() }})\n outer = promote inner }}\n val f = outer.get(0)\n return f() }}"
    ));
    assert_eq!(domain_of(&plan, "Node"), LifetimeDomain::Program, "{plan:?}");
    assert!(is_scoped(domain_of(&plan, "Vec<ArenaRef<Node>>")), "{plan:?}");
}

#[test]
fn hidden_roots_enum_slot_copy_path_copy_into_the_result_sink() {
    // `copy_ref_enum_into` (`return e` of a ref-holding enum bound in a loop): the copy is returned, not the slot.
    let plan = plan_of(&format!(
        "{NODE}enum E {{ A(r: ArenaRef<Node>), B }}\nfun mk(r: ArenaRef<Node>): E {{ return E.A(r) }}\nfun outer(r: ArenaRef<Node>): E {{ var i = 0\n while (true) {{ val e = mk(r)\n if (i == 2) {{ return e }}\n i = i + 1 }}\n return E.B }}\nfun main() {{ val n = Node(1)\n val r: ArenaRef<Node> = n\n val e = outer(r) }}"
    ));
    let (scoped, all) = count_scoped(&plan, "E");
    assert!(all >= 1 && scoped == all, "{plan:?}");
}

#[test]
fn hidden_roots_nullable_copy_path_closure_capture_promotes_the_payload() {
    // `copy_nullable_into` through a closure environment (see the nullable test above): payload promoted, slot scoped.
    let plan = plan_of(&format!(
        "{NODE}fun main(): i32 {{ var outer = Vec::<() -> i32>()\n {{ var inner = Vec::<() -> i32>()\n val n: Node? = Some(Node(7))\n inner.push(move (n) {{ -> if val x = n {{ x.id }} else {{ 0 }} }})\n outer = promote inner }}\n val f = outer.get(0)\n return f() }}"
    ));
    assert_eq!(count_scoped(&plan, "Node"), (0, 1), "{plan:?}");
    assert_eq!(count_scoped(&plan, "Option<Node>"), (1, 1), "{plan:?}");
}

// --- #418 logical lease-owner constraints, replayed through the call (`LeaseOwner::Param` / `Sink`) ---

#[test]
fn lease_owner_param_a_callee_leasing_an_argument_from_another_promotes_the_inner_object() {
    let src = |block: &str| {
        format!(
            "{NODE}class Holder {{ r: ArenaRef<Node> }}\nfun attach(tag: i32, h: &rw Holder, n: Node) {{ val r: ArenaRef<Node> = n\n h.r = r }}\nfun main(): i32 {{ val first = Node(1)\n var h = Holder(first)\n {block}\n return 0 }}"
        )
    };
    // A leading scalar `tag` must not shift the owner/object positions of the summary.
    // `h` outlives the block: the lease owned by `h`'s arena on the inner `n` needs `n` program-lived.
    let inner = plan_of(&src("{ val n = Node(7)\n attach(7, &rw h, move n) }"));
    assert_eq!(nodes(&inner)[1], LifetimeDomain::Program, "{inner:?}");
    // Negative control: `n` and `h` share the scope, so the lease is confined and nothing is promoted.
    let same = plan_of(&src("val n = Node(7)\n attach(7, &rw h, move n)"));
    assert!(same.iter().filter(|(c, ..)| c == "Node").skip(1).all(|(_, _, d)| is_scoped(*d)), "{same:?}");
}

#[test]
fn lease_owner_sink_a_factory_result_that_is_leased_by_its_caller_is_rooted_at_the_sink() {
    // `make` returns a fresh object and the caller leases it: a scoped dynamic arena of `make` would die on return.
    let plan = plan_of(&format!(
        "{NODE}fun make(k: i32): Node {{ return Node(k) }}\nfun main(): i32 {{ val a = make(1)\n val r: ArenaRef<Node> = a\n return 0 }}"
    ));
    assert_eq!(domain_of(&plan, "Node"), LifetimeDomain::Program, "{plan:?}");
    let plain = plan_of(&format!("{NODE}fun make(k: i32): Node {{ return Node(k) }}\nfun main(): i32 {{ val a = make(1)\n return a.id }}"));
    assert!(is_scoped(domain_of(&plain, "Node")), "{plain:?}");
}

// --- #418 call-site instances: the depth cap (2) merges conservatively ---

const CHAIN: &str = "fun make(k: i32): Node { return Node(k) }\nfun f1(k: i32): Node { return make(k) }\nfun f2(k: i32): Node { return f1(k) }\nfun f3(k: i32): Node { return f2(k) }\nfun f4(k: i32): Node { return f3(k) }\n";

#[test]
fn depth_cap_a_lease_at_the_end_of_a_chain_deeper_than_the_cap_still_reaches_the_allocation() {
    // `make` is four calls below `main`: instances past depth 2 share a node. The lease `main` takes on the result must
    // still reach the allocation (its plan is the most demanding instance), not be lost in the merge.
    let leased = plan_of(&format!("{NODE}{CHAIN}fun main(): i32 {{ val a = f4(1)\n val r: ArenaRef<Node> = a\n return 0 }}"));
    assert_eq!(domain_of(&leased, "Node"), LifetimeDomain::Program, "{leased:?}");
    let plain = plan_of(&format!("{NODE}{CHAIN}fun main(): i32 {{ val a = f4(1)\n return a.id }}"));
    assert!(is_scoped(domain_of(&plain, "Node")), "{plain:?}");
}

#[test]
fn depth_cap_one_demanding_context_among_many_makes_the_shared_allocation_program_lived() {
    // Two chains of different depth share `make`. Only one of them leases its result: the shared allocation takes the
    // stricter plan, and the unrelated `Other` allocation next to it is not dragged along.
    let plan = plan_of(&format!(
        "{NODE}class Other {{ v: i32 }}\n{CHAIN}fun main(): i32 {{ val keep = f4(1)\n val r: ArenaRef<Node> = keep\n val plain = f1(2)\n val o = Other(plain.id)\n return o.v }}"
    ));
    assert_eq!(domain_of(&plan, "Node"), LifetimeDomain::Program, "{plan:?}");
    assert!(is_scoped(domain_of(&plan, "Other")), "{plan:?}");
}

#[test]
fn depth_cap_parameters_are_substituted_at_any_depth_so_lease_owners_survive() {
    // A parameter is never merged: four relays below `main` the lease owner (another argument) is still replayed
    // exactly, so the inner object is promoted and the shared-scope control is not.
    let relays = "fun attach(h: &rw Holder, n: Node) { val r: ArenaRef<Node> = n\n h.r = r }\nfun r1(h: &rw Holder, n: Node) { attach(&rw h, move n) }\nfun r2(h: &rw Holder, n: Node) { r1(&rw h, move n) }\nfun r3(h: &rw Holder, n: Node) { r2(&rw h, move n) }\nfun r4(h: &rw Holder, n: Node) { r3(&rw h, move n) }\n";
    let src = |block: &str| format!("{NODE}class Holder {{ r: ArenaRef<Node> }}\n{relays}fun main(): i32 {{ val first = Node(1)\n var h = Holder(first)\n {block}\n return 0 }}");
    let inner = plan_of(&src("{ val n = Node(7)\n r4(&rw h, move n) }"));
    assert_eq!(nodes(&inner)[1], LifetimeDomain::Program, "{inner:?}");
    let same = plan_of(&src("val n = Node(7)\n r4(&rw h, move n)"));
    assert!(same.iter().filter(|(c, ..)| c == "Node").skip(1).all(|(_, _, d)| is_scoped(*d)), "{same:?}");
}

// --- #418 review: a hidden-root lease on a parameter is conditional on the *caller's* argument being dynamic ---

#[test]
fn conditional_root_a_parameter_that_is_dynamic_in_the_caller_is_rooted_at_the_result_sink() {
    // `outer` has a result sink, so outside a loop every call gets it (`call_result_sink`), though `outer` returns
    // something else. `mk` copies its parameter into a closure environment in that sink and roots the parameter's arena
    // from it, but only when that arena is dynamic: a fact only the caller can evaluate.
    let src = |dynamic: &str| {
        format!(
            "{NODE}fun mk(n: Node): () -> i32 {{ return move (n) {{ -> n.id }} }}\nfun outer(): Node {{ val n = Node(1)\n {dynamic}\n val f = mk(n)\n return Node(2) }}\nfun main(): i32 {{ val o = outer()\n return o.id }}"
        )
    };
    let dynamic = nodes(&plan_of(&src("val r: ArenaRef<Node> = n")));
    assert_eq!(dynamic[0], LifetimeDomain::Program, "{dynamic:?}");
    // Negative control: nothing makes `n` dynamic, the copy roots nothing, and it stays in `outer`.
    let lexical = nodes(&plan_of(&src("val k = n.id")));
    assert!(is_scoped(lexical[0]), "{lexical:?}");
}

// --- #418 review: every monotone change must trigger another round, whatever order the bodies are analysed in ---

/// The plan must be the same for every rotation, the reverse and a stride shuffle of the bodies.
fn assert_order_free(src: &str) {
    let (mono, tcx) = mono_of(src);
    let bodies = bork::mir::build::build_program_for_planner(&mono, &tcx).unwrap();
    let n = bodies.len();
    let base = derive_memory_plan(&bodies, &tcx);
    let rebuild = |order: &[usize]| {
        let mut again = bork::mir::build::build_program_for_planner(&mono, &tcx).unwrap();
        let mut slots: Vec<_> = again.drain(..).map(Some).collect();
        order.iter().map(|i| slots[*i].take().unwrap()).collect::<Vec<_>>()
    };
    let mut orders: Vec<Vec<usize>> = (0..n).map(|k| (0..n).map(|i| (i + k) % n).collect()).collect();
    orders.push((0..n).rev().collect());
    let stride = (2..n).find(|s| (0..n).all(|i| (0..n).filter(|j| (j * s) % n == i).count() == 1)).unwrap_or(1);
    orders.push((0..n).map(|j| (j * stride) % n).collect());
    for order in orders {
        let plan = derive_memory_plan(&rebuild(&order), &tcx);
        assert_eq!(plan, base, "order {order:?} changed the plan of:\n{src}");
    }
}

#[test]
fn order_free_call_site_instances_and_placement_changes() {
    // `make` is placed in a sink at one call site and in a region at another: `placed` goes `Some(sink)` -> `None`, which
    // changes no set length, yet the lease checks that read it must run again.
    assert_order_free(&format!(
        "{NODE}fun make(k: i32): Node {{ return Node(k) }}\nfun f1(k: i32): Node {{ return make(k) }}\nfun f2(k: i32): Node {{ return f1(k) }}\nfun inner(): i32 {{ val m = f2(1)\n val r: ArenaRef<Node> = m\n return 0 }}\nfun outer(): Node {{ return f2(2) }}\nfun main(): i32 {{ val a = outer()\n return inner() + a.id }}"
    ));
}

#[test]
fn order_free_lease_owners_through_relays() {
    assert_order_free(&format!(
        "{NODE}class Holder {{ r: ArenaRef<Node> }}\nfun attach(h: &rw Holder, n: Node) {{ val r: ArenaRef<Node> = n\n h.r = r }}\nfun r1(h: &rw Holder, n: Node) {{ attach(&rw h, move n) }}\nfun r2(h: &rw Holder, n: Node) {{ r1(&rw h, move n) }}\nfun main(): i32 {{ val first = Node(1)\n var h = Holder(first)\n {{ val n = Node(7)\n r2(&rw h, move n) }}\n return 0 }}"
    ));
}

#[test]
fn order_free_unknown_provenance_taint_and_recursion() {
    // Unresolved provenance taints fields (`bad`/`bad_all`) and promotes by class; mutual recursion feeds both back.
    assert_order_free(&format!(
        "{NODE}class H {{ r: Ref<Node> }}\nfun ping(n: Node, k: i32): i32 {{ if (k > 0) {{ return pong(n, k - 1) }}\n return n.id }}\nfun pong(n: Node, k: i32): i32 {{ return ping(n, k) }}\nfun keep(h: H): i32 {{ return 0 }}\nfun main(): i32 {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n val r: Ref<Node> = a\n val h = H(r)\n return ping(n, 3) + keep(h) }}"
    ));
}

#[test]
fn order_free_returned_arguments_and_hidden_roots() {
    assert_order_free(&format!(
        "{NODE}class B {{ n: Node }}\nfun wrap(n: Node): B {{ return B(n) }}\nfun outer(): B {{ val n = Node(1)\n return wrap(n) }}\nfun mk(n: Node): () -> i32 {{ return move (n) {{ -> n.id }} }}\nfun other(): Node {{ val n = Node(1)\n val r: ArenaRef<Node> = n\n val f = mk(n)\n return Node(2) }}\nfun main(): i32 {{ val b = outer()\n val o = other()\n return o.id }}"
    ));
}

#[test]
fn s3_a_leading_scalar_parameter_does_not_shift_the_summary_positions() {
    // `tag` carries nothing, so `n` is argument 1 and `m` argument 2 at the call; only `n` escapes.
    let src = |body: &str| {
        format!(
            "{NODE}fun stash(tag: i32, n: Node, m: Node) {{ var v = Vec::<() -> i32>()\n {body}\n val x = m.id + tag }}\nfun main() {{ val a = Node(1)\n val b = Node(2)\n stash(7, a, b) }}\n"
        )
    };
    escaped_then_scoped(&plan_of(&src("v.push(move (n) { -> n.id })")));
    // Negative control: nothing escapes, so both stay scoped.
    let plain = nodes(&plan_of(&src("val y = n.id")));
    assert!(plain.iter().all(|d| is_scoped(*d)), "{plain:?}");
}

fn copied_nullable(hide: bool, call: &str) -> String {
    let body = if hide {
        "var v = Vec::<() -> i32>()\n v.push(move (c) { -> if val q = c { q.id } else { 0 } })\n val y = m.id"
    } else {
        "val k = m.id\n val y = if val q = c { q.id } else { 0 }"
    };
    format!(
        "{NODE}fun keep(c: Node?, m: Node) {{ {body} }}\nfun relay(c: Node?, m: Node) {{ keep(move c, m) }}\n\
         fun main() {{ val xs: Node? = Some(Node(1))\n val b = Node(2)\n {call} }}\n"
    )
}

#[test]
fn s3_a_copied_nullable_parameter_keeps_its_payload_through_one_and_two_call_levels() {
    // `c` is copied into the closure's environment: the copy still holds the payload, which must outlive the caller's scope.
    for call in ["keep(move xs, b)", "relay(move xs, b)"] {
        escaped_then_scoped(&plan_of(&copied_nullable(true, call)));
    }
}

#[test]
fn s3_a_nullable_parameter_that_is_only_read_leaves_everything_scoped() {
    for call in ["keep(move xs, b)", "relay(move xs, b)"] {
        let d = nodes(&plan_of(&copied_nullable(false, call)));
        assert!(d.iter().all(|d| is_scoped(*d)), "{call}: {d:?}");
    }
}

// --- #420 review: call-site clones and owner confinement ---

/// `wrap` builds a holder, stores its (caller-owned) argument into it and returns the holder; `relays` forwards it.
fn wrapped(levels: usize, caller: &str) -> String {
    let mut src = format!("{NODE}class H {{ n: Node }}\nfun wrap(n: Node): H {{ val h = H(Node(9))\n h.n = move n\n return h }}\n");
    let mut inner = "wrap".to_string();
    for i in 1..=levels {
        src += &format!("fun r{i}(n: Node): H {{ return {inner}(move n) }}\n");
        inner = format!("r{i}");
    }
    src + &caller.replace("CALL", &inner)
}

const RETURNED: &str = "fun outer(): H { val n = Node(1)\n return CALL(move n) }\nfun main() { val h = outer() }";
const KEPT: &str = "fun main() { val n = Node(1)\n val h = CALL(move n) }";

#[test]
fn s3_a_holder_returned_through_call_levels_keeps_the_stored_argument_alive() {
    // `Node(1)` is the caller's object stored into the returned holder: Program at every depth. `Node(9)` is the callee's own
    // allocation, built in the callee's scope, and stays scoped.
    for levels in 0..=5 {
        let src = wrapped(levels, RETURNED);
        assert_eq!(domain_at(&src, "Node(1)"), LifetimeDomain::Program, "{levels} levels");
        assert!(is_scoped(domain_at(&src, "Node(9)")), "{levels} levels");
    }
}

#[test]
fn s3_a_holder_kept_local_confines_the_stored_argument_when_called_directly() {
    let src = wrapped(0, KEPT);
    assert!(is_scoped(domain_at(&src, "Node(1)")), "direct call, holder kept local");
    assert!(is_scoped(domain_at(&src, "Node(9)")));
}

#[test]
fn s3_the_clone_depth_cap_only_loses_precision_never_soundness() {
    // Clones nest to depth 2; past it they share one node. The result must then not change with more levels, and for a kept
    // holder it may only be as conservative as at the cap. (Through a relay the passed object is already Program at one
    // level: imprecise, never unsound.)
    let at_cap = domain_at(&wrapped(2, KEPT), "Node(1)");
    for levels in 3..=5 {
        assert_eq!(domain_at(&wrapped(levels, KEPT), "Node(1)"), at_cap, "{levels} levels past the cap");
    }
    assert_eq!(at_cap, LifetimeDomain::Program);
}

#[test]
fn s3_a_local_owner_that_is_proven_local_does_not_promote_the_parameter() {
    // `h` is this body's own object and nothing lets it escape: the lease it owns on the parameter is confined.
    let src = format!(
        "{NODE}class Holder {{ r: ArenaRef<Node> }}\nfun f(n: Node) {{ val z = Node(9)\n var h = Holder(z)\n val r: ArenaRef<Node> = n\n h.r = r\n val k = 1 }}\nfun main() {{ val n = Node(1)\n f(move n) }}"
    );
    assert!(nodes(&plan_of(&src)).iter().all(|d| is_scoped(*d)), "{:?}", plan_of(&src));
}

#[test]
fn s3_a_local_owner_that_escapes_promotes_the_parameter() {
    let src = format!(
        "{NODE}class Holder {{ r: ArenaRef<Node> }}\nfun f(n: Node) {{ val z = Node(9)\n var h = Holder(z)\n val r: ArenaRef<Node> = n\n h.r = r\n var v = Vec::<() -> i32>()\n v.push(move (h) {{ -> if val q = h.r {{ q.id }} else {{ 0 }} }}) }}\nfun main() {{ val n = Node(1)\n f(move n) }}"
    );
    let plan = nodes(&plan_of(&src));
    assert_eq!(plan.last(), Some(&LifetimeDomain::Program), "{plan:?}");
}

#[test]
fn s3_copying_a_scalar_array_field_does_not_promote_the_source_object() {
    // `dst` is made program-lived by a closure capturing it; the array copy holds only `i32` bytes, so `src` stays scoped.
    let src = format!(
        "{NODE}class Src {{ ids: [i32; 1] }}\nclass Dst {{ ids: [i32; 1] }}\nfun f(src: Src) {{ val dst = Dst([0])\n dst.ids = src.ids\n var v = Vec::<() -> i32>()\n v.push(move (dst) {{ -> dst.ids[0] }}) }}\nfun main() {{ val s = Src([0])\n f(move s) }}\n"
    );
    let plan = plan_of(&src);
    let class_domain = |c: &str| plan.iter().find(|(n, ..)| n == c).map(|(.., d)| *d);
    assert_eq!(class_domain("Dst"), Some(LifetimeDomain::Program), "{plan:?}");
    assert!(class_domain("Src").is_some_and(is_scoped), "scalar array copy must not promote its source: {plan:?}");
}

/// MIR-level. Unlike an array element store, `Some(Node(1))` publishes nothing when it is built, so the only thing that can
/// make the argument program-lived is the `CopyInto` of the nullable into the held `h`: with the planner's handle tracking
/// in `CopyInto` switched off, `Node(1)` stays scoped (checked by mutation when this test was written).
#[test]
fn s3_copy_into_of_a_nullable_registers_the_lease_on_its_payload_in_mir() {
    use bork::mir::body::StmtKind;
    let src = |store: &str| {
        format!(
            "{NODE}class Holder {{ o: Node? }}\nfun f(c: Node?) {{ val h = Holder(None)\n {store}\n var v = Vec::<() -> i32>()\n v.push(move (h) {{ -> if val q = h.o {{ q.id }} else {{ 0 }} }}) }}\nfun main() {{ val a: Node? = Some(Node(1))\n f(move a) }}\n"
        )
    };
    let probe = |store: &str| {
        let text = src(store);
        let (mono, tcx) = mono_of(&text);
        let bodies = bork::mir::build::build_program_for_planner(&mono, &tcx).unwrap();
        let f = bodies.iter().find(|b| b.name == "f").unwrap();
        let copies = f
            .blocks
            .iter()
            .flat_map(|b| &b.stmts)
            .filter(|s| matches!(&s.kind, StmtKind::CopyInto { src, .. } if tcx.is_nullable(f.locals[src.local.0 as usize].ty)))
            .count();
        let at = text.find("Node(1)").unwrap();
        let plan = derive_memory_plan(&bodies, &tcx);
        let domain = plan.allocations.iter().find(|a| a.allocation_site.start <= at && at < a.allocation_site.end).map(|a| a.lifetime_domain).unwrap();
        (copies, domain)
    };
    let (copies, domain) = probe("h.o = move c");
    assert!(copies >= 1, "the store must lower to a CopyInto of the nullable");
    assert_eq!(domain, LifetimeDomain::Program, "the CopyInto of the nullable into the program-lived `h` must lease `Node(1)`");
    // Negative control: without the store nothing connects `Node(1)` to `h`.
    let (_, domain) = probe("val k = 1");
    assert!(is_scoped(domain), "{domain:?}");
}

/// The domain of the allocation whose source text starts at `needle` (the first occurrence in `src`).
fn domain_at(src: &str, needle: &str) -> LifetimeDomain {
    let at = src.find(needle).unwrap_or_else(|| panic!("no `{needle}` in the source"));
    let (mono, _) = mono_of(src);
    let hits: Vec<_> = mono.memory_plan.allocations.iter().filter(|a| a.allocation_site.start <= at && at < a.allocation_site.end).collect();
    assert_eq!(hits.len(), 1, "allocation of `{needle}`: {:?}", mono.memory_plan.allocations.iter().map(|a| (a.allocation_site, a.lifetime_domain)).collect::<Vec<_>>());
    hits[0].lifetime_domain
}

// --- #388: the `adaptive` flag follows the type of the slot each op writes ---

fn planner_mir(src: &str) -> String {
    let (mono, tcx) = mono_of(src);
    let bodies = bork::mir::build::build_program_for_planner(&mono, &tcx).unwrap();
    bodies.iter().map(|b| bork::mir::print::print_body(b, &tcx)).collect::<Vec<_>>().join("\n")
}

/// `Ref<Node>` and `ArenaRef<Node>` twins: the same shapes, one adaptive.
fn flag_program(kind: &str) -> String {
    format!(
        "class Node {{ id: i32\n parent: {kind}<Node> }}\n\
         fun main() {{\n\
             val a = Node(1, None)\n\
             var r: {kind}<Node> = move a\n\
             val b = Node(2, None)\n\
             r = move b\n\
             val c = Node(3, move r)\n\
         }}\n"
    )
}

#[test]
fn builder_sets_adaptive_on_create_store_and_rehome_by_slot_type() {
    let (adaptive, plain) = (planner_mir(&flag_program("Ref")), planner_mir(&flag_program("ArenaRef")));
    for site in ["ref_create_adaptive", "ref_store_fresh_adaptive", "ref_store_adaptive"] {
        assert!(adaptive.contains(site), "missing `{site}` in:\n{adaptive}");
    }
    assert!(!plain.contains("_adaptive"), "ArenaRef twin must carry no adaptive op:\n{plain}");
    assert!(plain.contains("ref_store_fresh"), "{plain}");
}

fn lines_with<'a>(mir: &'a str, needle: &str) -> Vec<&'a str> {
    mir.lines().filter(|l| l.contains(needle)).collect()
}

#[test]
fn array_element_stores_carry_the_flag_of_the_element_type() {
    let program = |kind: &str| {
        format!(
            "class Node {{ id: i32 }}\nfun main() {{\n val a = Node(1)\n val b = Node(2)\n val r: {kind}<Node> = a\n val s: {kind}<Node> = b\n var xs = [move r]\n xs[0] = move s\n}}\n"
        )
    };
    let (adaptive, plain) = (planner_mir(&program("Ref")), planner_mir(&program("ArenaRef")));
    // The literal initialises a fresh element, the index assignment overwrites a live one.
    let elements = lines_with(&adaptive, "label \"[]\"");
    assert_eq!(elements.len(), 2, "{adaptive}");
    assert!(elements.iter().all(|l| l.contains("ref_store") && l.contains("_adaptive")), "{elements:?}");
    assert!(elements.iter().any(|l| l.contains("ref_store_fresh_adaptive")) && elements.iter().any(|l| !l.contains("fresh")), "{elements:?}");
    let plain_elements = lines_with(&plain, "label \"[]\"");
    assert_eq!(plain_elements.len(), 2, "{plain}");
    assert!(plain_elements.iter().all(|l| !l.contains("_adaptive")), "{plain_elements:?}");
}

#[test]
fn rehome_into_the_result_sink_carries_the_flag_of_the_returned_type() {
    let program = |kind: &str| {
        format!("class Node {{ id: i32 }}\nfun make(n: Node): {kind}<Node> {{\n val r: {kind}<Node> = n\n return r\n}}\nfun main() {{\n val a = Node(1)\n val r = make(a)\n}}\n")
    };
    let (adaptive, plain) = (planner_mir(&program("Ref")), planner_mir(&program("ArenaRef")));
    assert_eq!(lines_with(&adaptive, "ref_rehome").len(), 1, "{adaptive}");
    assert!(lines_with(&adaptive, "ref_rehome")[0].contains("ref_rehome_adaptive owner=result_sink"), "{adaptive}");
    assert!(lines_with(&plain, "ref_rehome").iter().all(|l| l.contains("ref_rehome owner=result_sink")), "{plain}");
}

// --- #482: closure carrying captured `Ref`/`ArenaRef` targets escaping via call or return ---

/// Checks that the executable lowering + full lease verifier succeed for `src`.
fn assert_verifies(src: &str) {
    let (mono, tcx) = mono_of(src);
    let bodies = bork::mir::build::build_program(&mono, &tcx).unwrap_or_else(|e| panic!("build_program failed: {e:?}\n{src}"));
    let sums = bork::mir::Summaries::of(&bodies, &tcx);
    for b in &bodies {
        let errs = bork::mir::safepoint::verify_executable_with(b, &tcx, &sums);
        assert!(errs.is_empty(), "verifier failed for `{}`: {errs:?}\n{src}", b.name);
    }
}

#[test]
fn c482_closure_capturing_arena_ref_passed_to_call_promotes_target() {
    // D7: direct move closure capturing `ArenaRef` passed to a known callee.
    let src = format!(
        "{NODE}fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         return read(g) }}"
    );
    let plan = plan_of(&src);
    assert_published(&plan);
    assert_verifies(&src);
}

#[test]
fn c482_closure_capturing_two_arena_refs_promotes_both() {
    // D2-style: closure capturing two `ArenaRef<Node>` values passed to a call.
    let src = format!(
        "{NODE}fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val a: ArenaRef<Node> = Node(7)\n\
         val b: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (a, b) {{ -> (a?.id ?: 0) + (b?.id ?: 0) }}\n\
         return read(g) }}"
    );
    let plan = plan_of(&src);
    assert_eq!(plan.iter().filter(|(c, ..)| c == "Node").count(), 2, "{plan:?}");
    assert_published(&plan);
    assert_verifies(&src);
}

#[test]
fn c482_non_move_closure_and_adaptive_ref_and_object_only_and_local_call() {
    // Non-move closure capturing `ArenaRef` passed to a call -> Program.
    let non_move = format!(
        "{NODE}fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         return read({{ -> if val m = k {{ m.id }} else {{ 0 }} }}) }}"
    );
    assert_published(&plan_of(&non_move));
    assert_verifies(&non_move);

    // Adaptive `Ref<Node>` captured and passed -> Program (P1').
    let adaptive = format!(
        "{NODE}fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val a: ArenaRef<Node> = Node(8)\n\
         val k: Ref<Node> = a\n\
         return read(move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}) }}"
    );
    assert_published(&plan_of(&adaptive));
    assert_verifies(&adaptive);

    // Closure capturing only a plain object, passed to a call -> stays scoped.
    let obj_only = "class P { x: i32 }\nfun read(f: () -> i32): i32 { return f() }\n\
        fun main(): i32 { val p = P(4)\n val g: () -> i32 = move (p) { -> p.x }\n return read(g) }";
    let p = plan_of(obj_only);
    assert!(is_scoped(domain_of(&p, "P")), "{p:?}");
    assert_verifies(obj_only);

    // Closure capturing `ArenaRef`, called locally (never passed or returned) -> stays scoped (D4).
    let local_only = format!(
        "{NODE}fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         return g() }}"
    );
    let lp = plan_of(&local_only);
    assert!(is_scoped(domain_of(&lp, "Node")), "{lp:?}");
    assert_verifies(&local_only);
}

#[test]
fn c482_nested_closure_and_call_closure_promote_target() {
    let nested = format!(
        "{NODE}fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         val inner: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         val outer: () -> i32 = move (inner) {{ -> inner() }}\n\
         return read(outer) }}"
    );
    assert_published(&plan_of(&nested));
    assert_verifies(&nested);

    let via_closure = format!(
        "{NODE}fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         val call_it: (() -> i32) -> i32 = {{ f -> f() }}\n\
         return call_it(g) }}"
    );
    assert_published(&plan_of(&via_closure));
    assert_verifies(&via_closure);
}

#[test]
fn c482_unknown_callee_and_borrow_mir_mutations_promote_target() {
    use bork::mir::body::{Operand, Rvalue, StmtKind, TermKind};
    let src = format!(
        "{NODE}fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         return read(g) }}"
    );
    let (mono, tcx) = mono_of(&src);

    // Unknown callee: rename `callee` in `TermKind::Call` to a name absent from `bodies`.
    let mut unknown_bodies = bork::mir::build::build_program_for_planner(&mono, &tcx).unwrap();
    let main = unknown_bodies.iter_mut().find(|b| b.name == "main").unwrap();
    let mut renamed = false;
    for block in &mut main.blocks {
        if let Some(t) = &mut block.term {
            if let TermKind::Call { callee, .. } = &mut t.kind {
                if callee == "read" {
                    *callee = "unknown_external_callee".into();
                    renamed = true;
                }
            }
        }
    }
    assert!(renamed, "expected call to `read`");
    let unknown_plan = derive_memory_plan(&unknown_bodies, &tcx);
    assert_published(&summarize(&unknown_plan));

    // Borrow: replace `Assign(dst, Rvalue::Use(op))` of a callable local with `StmtKind::Borrow`.
    let mut borrow_bodies = bork::mir::build::build_program_for_planner(&mono, &tcx).unwrap();
    let main = borrow_bodies.iter_mut().find(|b| b.name == "main").unwrap();
    let mut replaced = false;
    for block in &mut main.blocks {
        for s in &mut block.stmts {
            if let StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(p) | Operand::Move(p))) = &s.kind {
                if tcx.is_callable(main.locals[p.local.0 as usize].ty) && dst.is_bare() && p.is_bare() {
                    s.kind = StmtKind::Borrow { dst: dst.clone(), src: p.clone(), rw: false };
                    replaced = true;
                }
            }
        }
    }
    assert!(replaced, "expected callable Use assignment to rewrite into Borrow");
    let borrow_plan = derive_memory_plan(&borrow_bodies, &tcx);
    assert_published(&summarize(&borrow_plan));
}

#[test]
fn c482_holder_projection_whole_nested_captured_alias_and_move() {
    let cases = [
        // read(h.cb)
        format!(
            "{NODE}class H {{ cb: () -> i32 }}\nfun read(f: () -> i32): i32 {{ return f() }}\n\
             fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
             val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
             val h = H(g)\n return read(h.cb) }}"
        ),
        // holder passed whole
        format!(
            "{NODE}class H {{ cb: () -> i32 }}\nfun read_h(h: H): i32 {{ return h.cb() }}\n\
             fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
             val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
             val h = H(g)\n return read_h(h) }}"
        ),
        // read(o.h.cb)
        format!(
            "{NODE}class H {{ cb: () -> i32 }}\nclass O {{ h: H }}\nfun read(f: () -> i32): i32 {{ return f() }}\n\
             fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
             val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
             val h = H(g)\n val o = O(h)\n return read(o.h.cb) }}"
        ),
        // holder captured by another closure
        format!(
            "{NODE}class H {{ cb: () -> i32 }}\nfun read(f: () -> i32): i32 {{ return f() }}\n\
             fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
             val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
             val h = H(g)\n val w: () -> i32 = move (h) {{ -> h.cb() }}\n return read(w) }}"
        ),
        // alias and move of holder
        format!(
            "{NODE}class H {{ cb: () -> i32 }}\nfun read(f: () -> i32): i32 {{ return f() }}\n\
             fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
             val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
             val h = H(g)\n val h2 = h\n val h3 = move h2\n return read(h3.cb) }}"
        ),
    ];
    for src in cases {
        assert_published(&plan_of(&src));
        assert_verifies(&src);
    }
}

#[test]
fn c482_holder_precision_orders_overwrites_and_two_fields() {
    // Different holder types: passing the clean one leaves `Node` scoped.
    let diff_types = format!(
        "{NODE}class H1 {{ cb: () -> i32 }}\nclass H2 {{ cb: () -> i32 }}\n\
         fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         val h1 = H1(g)\n val h2 = H2({{ -> 1 }})\n return read(h2.cb) }}"
    );
    let dp = plan_of(&diff_types);
    assert!(is_scoped(domain_of(&dp, "Node")), "{dp:?}");
    assert_verifies(&diff_types);

    // Same holder type, "with Ref, then clean" (fixed by D.1: stays scoped).
    let ref_then_clean = format!(
        "{NODE}class H {{ cb: () -> i32 }}\nfun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         val h1 = H(g)\n val h2 = H({{ -> 1 }})\n return read(h2.cb) }}"
    );
    let rtc = plan_of(&ref_then_clean);
    assert!(is_scoped(domain_of(&rtc, "Node")), "{rtc:?}");
    assert_verifies(&ref_then_clean);

    // Same holder type, "clean, then with Ref" (fixed by D.1: stays scoped).
    let clean_then_ref = format!(
        "{NODE}class H {{ cb: () -> i32 }}\nfun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val h1 = H({{ -> 1 }})\n\
         val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         val h2 = H(g)\n return read(h1.cb) }}"
    );
    let ctr = plan_of(&clean_then_ref);
    assert!(is_scoped(domain_of(&ctr, "Node")), "{ctr:?}");
    assert_verifies(&clean_then_ref);

    // Field overwrite into holder (clean -> Ref) and out of holder (Ref -> clean).
    let overwrite_in = format!(
        "{NODE}class H {{ cb: () -> i32 }}\nfun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ var h = H({{ -> 1 }})\n\
         val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         h.cb = move g\n return read(h.cb) }}"
    );
    assert_published(&plan_of(&overwrite_in));
    assert_verifies(&overwrite_in);

    let overwrite_out = format!(
        "{NODE}class H {{ cb: () -> i32 }}\nfun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         var h = H(g)\n h.cb = {{ -> 1 }}\n return read(h.cb) }}"
    );
    assert_published(&plan_of(&overwrite_out));
    assert_verifies(&overwrite_out);

    // Overwriting whole closure (fixed by D.2: flow-sensitive kill keeps Node scoped).
    let overwrite_closure = format!(
        "{NODE}fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         var f = move g\n f = {{ -> 1 }}\n return read(move f) }}"
    );
    let oc = plan_of(&overwrite_closure);
    assert!(is_scoped(domain_of(&oc, "Node")), "{oc:?}");
    assert_verifies(&overwrite_closure);

    // Two fields in holder, reading the clean field (fixed by D.3: per-field fcaps keeps Node scoped).
    let two_fields = format!(
        "{NODE}class H {{ a: () -> i32\n b: () -> i32 }}\nfun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         val h = H(g, {{ -> 1 }})\n return read(h.b) }}"
    );
    let tf = plan_of(&two_fields);
    assert!(is_scoped(domain_of(&tf, "Node")), "{tf:?}");
    assert_verifies(&two_fields);
}

#[test]
fn c482_cfg_join_loop_late_caps_and_issue_c() {
    let join = format!(
        "{NODE}fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         var f: () -> i32 = {{ -> 1 }}\n if (true) {{ f = move g }}\n return read(move f) }}"
    );
    assert_published(&plan_of(&join));
    assert_verifies(&join);

    let in_loop = format!(
        "{NODE}fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         var i = 0\n var s = 0\n while (i < 2) {{ s = s + read(g)\n i = i + 1 }}\n return s }}"
    );
    assert_published(&plan_of(&in_loop));
    assert_verifies(&in_loop);

    let late_caps = format!(
        "{NODE}class H {{ cb: () -> i32 }}\nfun read_h(h: &H): i32 {{ return h.cb() }}\n\
         fun main(): i32 {{ val node = Node(8)\n var h = H({{ -> 1 }})\n\
         var i = 0\n var s = 0\n var flip = true\n\
         while (i < 4) {{ s = s + read_h(&h)\n\
         if (flip) {{ val k: ArenaRef<Node> = node\n h = H(move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}) }} else {{ h = H({{ -> 1 }}) }}\n\
         flip = !flip\n i = i + 1 }}\n return s }}"
    );
    assert_published(&plan_of(&late_caps));
    assert_verifies(&late_caps);

    // Issue C (fixed by E + D.1): sibling holder stays in `current` and `Node` stays scoped.
    let issue_c = format!(
        "{NODE}class H {{ cb: () -> i32 }}\n\
         fun mk(): H {{ val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n\
         val h0 = H({{ -> 1 }})\n val x = H(g)\n return h0 }}\n\
         fun main(): i32 {{ val h = mk()\n return 0 }}"
    );
    let ic = plan_of(&issue_c);
    assert!(is_scoped(domain_of(&ic, "Node")), "{ic:?}");
    assert_verifies(&issue_c);
}

#[test]
fn c482_issues_a_b_e_domains_and_verification() {
    // Issue A: callable returned by a call does not poison unrelated scoped arena (both clean and FreshFree-capturing).
    let a_clean = format!(
        "{NODE}fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun mk(): () -> i32 {{ return {{ -> 1 }} }}\n\
         fun main(): i32 {{ val a: ArenaRef<Node> = Node(1)\n val f = mk()\n return read(f) }}"
    );
    let ap = plan_of(&a_clean);
    assert!(is_scoped(domain_of(&ap, "Node")), "{ap:?}");
    assert_verifies(&a_clean);

    let a_fresh = format!(
        "{NODE}fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun mk(): () -> i32 {{ val n: ArenaRef<Node> = Node(2)\n return move (n) {{ -> n?.id ?: 0 }} }}\n\
         fun main(): i32 {{ val a: ArenaRef<Node> = Node(1)\n val f = mk()\n return read(f) }}"
    );
    assert!(is_scoped(domain_at(&a_fresh, "Node(1)")), "unrelated Node(1) in main must stay scoped");
    assert_eq!(domain_at(&a_fresh, "Node(2)"), LifetimeDomain::Program, "captured Node(2) in mk is Program");
    assert_verifies(&a_fresh);

    // Issue B: field-read `Ref` passed to a call promotes only the stored target; `other` stays scoped.
    let b_src = format!(
        "{NODE}class R {{ r: ArenaRef<Node> }}\nfun id(a: ArenaRef<Node>): i32 {{ return 1 }}\n\
         fun main(): i32 {{ val a: ArenaRef<Node> = Node(8)\n val other: ArenaRef<Node> = Node(1)\n\
         val x = R(a)\n val k = x.r\n return id(k) }}"
    );
    assert_eq!(domain_at(&b_src, "Node(8)"), LifetimeDomain::Program);
    assert!(is_scoped(domain_at(&b_src, "Node(1)")), "unrelated `other` must stay scoped");
    assert_verifies(&b_src);

    // Issue E: non-returned sibling holder of return type stays in `current`; its target stays scoped.
    let e_src = format!(
        "{NODE}class H {{ r: ArenaRef<Node> }}\n\
         fun mk(): H {{ val a: ArenaRef<Node> = Node(1)\n val b: ArenaRef<Node> = Node(2)\n\
         val h0 = H(a)\n val x = H(b)\n return h0 }}\n\
         fun main(): i32 {{ val h = mk()\n return 1 }}"
    );
    assert_eq!(domain_at(&e_src, "Node(1)"), LifetimeDomain::Program);
    assert!(is_scoped(domain_at(&e_src, "Node(2)")), "non-returned sibling target must stay scoped");
    assert_verifies(&e_src);
}

#[test]
fn pr491_review_domains_proj_holder_and_holder_overwrite() {
    // Projected holder `rh(o.h)` must promote `Node` to Program just like `val z = o.h; rh(z)`.
    let proj_holder = format!(
        "{NODE}class H {{ cb: () -> i32 }}\nclass OH {{ h: H }}\nfun rh(h: H): i32 {{ return h.cb() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n val g: () -> i32 = move (k) {{ -> k?.id ?: 0 }}\n\
         val h = H(g)\n val o = OH(h)\n return rh(o.h) }}"
    );
    let local_holder = format!(
        "{NODE}class H {{ cb: () -> i32 }}\nclass OH {{ h: H }}\nfun rh(h: H): i32 {{ return h.cb() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n val g: () -> i32 = move (k) {{ -> k?.id ?: 0 }}\n\
         val h = H(g)\n val o = OH(h)\n val z = o.h\n return rh(z) }}"
    );
    assert_eq!(domain_of(&plan_of(&proj_holder), "Node"), LifetimeDomain::Program);
    assert_eq!(domain_of(&plan_of(&local_holder), "Node"), LifetimeDomain::Program);
    assert_verifies(&proj_holder);
    assert_verifies(&local_holder);

    // D.2 for whole holder overwrite: `var h = H(g); h = H({ -> 1 }); read(h.cb)` keeps `Node` scoped.
    let holder_over = format!(
        "{NODE}class H {{ cb: () -> i32 }}\nfun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n val g: () -> i32 = move (k) {{ -> k?.id ?: 0 }}\n\
         var h = H(g)\n h = H({{ -> 1 }})\n return read(h.cb) }}"
    );
    let ho = plan_of(&holder_over);
    assert!(is_scoped(domain_of(&ho, "Node")), "overwritten holder must stay scoped: {ho:?}");
    assert_verifies(&holder_over);
}

#[test]
fn c482_params_wrappers_field_ref_and_dynamic_object_not_overpromoted() {
    // Captured ArenaRef param promotes caller arg.
    let param_arena_ref = format!(
        "{NODE}fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun pass(a: ArenaRef<Node>): i32 {{ return read(move (a) {{ -> a?.id ?: 0 }}) }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(3)\n return pass(k) }}"
    );
    assert_published(&plan_of(&param_arena_ref));
    assert_verifies(&param_arena_ref);

    // Wrapper calling wrapper promotes caller arg.
    let wrapper = format!(
        "{NODE}fun read(f: () -> i32): i32 {{ return f() }}\n\
         fun inner(a: ArenaRef<Node>): i32 {{ return read(move (a) {{ -> a?.id ?: 0 }}) }}\n\
         fun outer(a: ArenaRef<Node>): i32 {{ return inner(a) }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(3)\n return outer(k) }}"
    );
    assert_published(&plan_of(&wrapper));
    assert_verifies(&wrapper);

    // `val k = x.r` captured and passed -> Program.
    let field_ref_cap = format!(
        "{NODE}class R {{ r: ArenaRef<Node> }}\nfun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val a: ArenaRef<Node> = Node(8)\n val x = R(a)\n val k = x.r\n\
         return read(move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}) }}"
    );
    assert_published(&plan_of(&field_ref_cap));
    assert_verifies(&field_ref_cap);

    // Ref + plain object: only `Node` is promoted, `P` stays scoped.
    let ref_plus_obj = format!(
        "{NODE}class P {{ x: i32 }}\nfun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n val p = P(4)\n\
         val g: () -> i32 = move (k, p) {{ -> (k?.id ?: 0) + p.x }}\n return read(g) }}"
    );
    let po = plan_of(&ref_plus_obj);
    assert_published(&po);
    assert!(is_scoped(domain_of(&po, "P")), "{po:?}");
    assert_verifies(&ref_plus_obj);

    // Ref + dynamic object (`val pr: ArenaRef<P> = p` NOT captured): `Node` is Program, `P` is Dynamic and scoped!
    // This proves `caps` is strictly narrower than `org ∩ dynamic`.
    let ref_plus_dyn_obj = format!(
        "{NODE}class P {{ x: i32 }}\nfun read(f: () -> i32): i32 {{ return f() }}\n\
         fun main(): i32 {{ val k: ArenaRef<Node> = Node(8)\n val p = P(4)\n val pr: ArenaRef<P> = p\n\
         val g: () -> i32 = move (k, p) {{ -> (k?.id ?: 0) + p.x }}\n return read(g) }}"
    );
    let pdo = plan_of(&ref_plus_dyn_obj);
    assert_published(&pdo);
    assert_eq!(class_of(&pdo, "P"), ArenaClass::Dynamic, "{pdo:?}");
    assert!(is_scoped(domain_of(&pdo, "P")), "P must stay scoped (not promoted via org ∩ dynamic): {pdo:?}");
    assert_verifies(&ref_plus_dyn_obj);

    // Closure returned from function (no other arena) and holder with closure returned from function.
    let ret_closure = format!(
        "{NODE}fun mk(): () -> i32 {{ val k: ArenaRef<Node> = Node(8)\n\
         return move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }} }}\n\
         fun main(): i32 {{ val f = mk()\n return f() }}"
    );
    assert_verifies(&ret_closure);

    let ret_holder = format!(
        "{NODE}class H {{ cb: () -> i32 }}\nfun mk(): H {{ val k: ArenaRef<Node> = Node(8)\n\
         val g: () -> i32 = move (k) {{ -> if val m = k {{ m.id }} else {{ 0 }} }}\n return H(g) }}\n\
         fun main(): i32 {{ val h = mk()\n return h.cb() }}"
    );
    assert_published(&plan_of(&ret_holder));
    assert_verifies(&ret_holder);

    // `id(x.r)` (projected Ref, single arena) compiles cleanly.
    let proj_ref = format!(
        "{NODE}class R {{ r: ArenaRef<Node> }}\nfun id(a: ArenaRef<Node>): i32 {{ return 1 }}\n\
         fun main(): i32 {{ val a: ArenaRef<Node> = Node(8)\n val x = R(a)\n return id(x.r) }}"
    );
    assert_verifies(&proj_ref);
}

#[test]
fn c482_d2_exact_closure_and_separate_arena_ref_arg() {
    let src = format!(
        "{NODE}fun take(f: () -> i32, r: ArenaRef<Node>): i32 {{ return f() + (r?.id ?: 0) }}\n\
         fun main(): i32 {{ val a: ArenaRef<Node> = Node(7)\n\
         val b: ArenaRef<Node> = Node(8)\n\
         val c: ArenaRef<Node> = Node(9)\n\
         val g: () -> i32 = move (a) {{ -> a?.id ?: 0 }}\n\
         return take(g, b) + (c?.id ?: 0) }}"
    );
    assert_eq!(domain_at(&src, "Node(7)"), LifetimeDomain::Program);
    assert_eq!(domain_at(&src, "Node(8)"), LifetimeDomain::Program);
    assert!(is_scoped(domain_at(&src, "Node(9)")));
    assert_verifies(&src);
}

#[test]
fn bench_workload_placement() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/bench_adaptive");
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .expect("tools/bench_adaptive must exist")
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".bork.in")))
        .collect();
    entries.sort();
    assert_eq!(entries.len(), 32, "expected 25 primary + 7 helper workloads");

    let mut failures = Vec::new();
    for path in entries {
        let name = path.file_name().unwrap().to_string_lossy().trim_end_matches(".bork.in").to_string();
        let src = std::fs::read_to_string(&path)
            .unwrap()
            .replace("REP", "10")
            .replace(" L", " 10")
            .replace("(L)", "(10)");
        let mut result = check(&src);
        if !result.is_ok() {
            failures.push(format!("{name}: {:?}", result.diagnostics));
            continue;
        }
        let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
        let mono = match bork::mono::monomorphize_unchecked(&hir, &mut result.tcx, &report) {
            Ok(m) => m,
            Err(e) => {
                failures.push(format!("{name}: mono err: {e:?}"));
                continue;
            }
        };
        let plan = summarize(&mono.memory_plan);
        let check_dyn = |failures: &mut Vec<String>, cls: ArenaClass, dom: LifetimeDomain, label: &str| {
            if (cls, dom) != (ArenaClass::Dynamic, LifetimeDomain::Program) {
                failures.push(format!("{name}: {label} got ({cls:?}, {dom:?}) in {plan:?}"));
            }
        };
        match name.as_str() {
            "arena_baseline" | "survivors_ctl_1" | "survivors_ctl_1000" | "survivors_ctl_10000" | "op_alloc_ctl" => {}
            "adaptive_large_group_retention" => {
                check_dyn(&mut failures, class_of(&plan, "Small"), domain_of(&plan, "Small"), "Small");
                check_dyn(&mut failures, class_of(&plan, "Big"), domain_of(&plan, "Big"), "Big");
            }
            "survivors_1" | "survivors_1000" | "survivors_10000" => {
                for (c, cls, dom) in &plan {
                    if c == "Tiny" {
                        check_dyn(&mut failures, *cls, *dom, "Tiny");
                    }
                }
            }
            "ref_baseline" | "ref_graph_1m" | "long_cascade" | "weak_observation_heavy" => {
                if !plan.iter().any(|(c, cls, _)| c == "Node" && *cls == ArenaClass::Dynamic) {
                    failures.push(format!("{name}: no Dynamic Node in {plan:?}"));
                }
            }
            "last_root_then_idle_loop" => {
                for (c, cls, dom) in &plan {
                    if c == "Node" {
                        check_dyn(&mut failures, *cls, *dom, c);
                    }
                }
            }
            _ => {
                for (c, cls, dom) in &plan {
                    if c == "Node" {
                        check_dyn(&mut failures, *cls, *dom, c);
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "workload frontend failures:\n{}", failures.join("\n"));
}
