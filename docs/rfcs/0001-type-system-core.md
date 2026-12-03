# RFC 0001: Core type-system decisions (TS-P0-02, issue #29)

- **Status:** Proposed
- **Date:** 2026-10-17
- **Issue:** #29 (epic: core-types, Phase 0)
- **Baseline:** [`docs/type-system/inventory.md`](../type-system/inventory.md) (#28) describes what the compiler does today.
- **Supersedes:** the line "no general generics" in `docs/type-system/inventory.md` and in `docs/superpowers/specs/2026-10-16-vec-design.md`. `Vec<T>` stays built-in until the generics phase (#45, #68) replaces it with a regular generic.

## Motivation

The type-system work in #31 to #69 fixes representation choices that are expensive to undo
(`DefId`/`TyId`, interning, generics, enums, traits, `Option`). This RFC decides the
semantic questions up front so those issues implement them instead of choosing them silently.

Today: types are nominal by class name string (`TyKind::Named(String)`, `src/hir/ty.rs`); there is no
subtyping; `T?` is `Option<T>` (revised by #54); `ArenaRef<T>` is a separate
`TyKind::ManagedRef` that is "presence-capable" like `T?` (`Ty::is_presence_capable`); `Unknown`
doubles as the error type; `Vec` and `Range` are hardcoded kinds; compatibility is structural `Ty`
equality (there is no central assignability function).

Each section below has: Decision, Rationale, Rejected alternatives, Consequences, Depends on.

## 1. Nominal typing only; no class subtyping

**Decision.** Two class types are the same type only if they are the same definition. A class is never
a subtype of another class. Shared behaviour is expressed with traits (#55). `&T` is **not** a subtype
of `T` and `T` is not a subtype of `&T`. Moving between them is an explicit operation (borrow `&x`,
read through the reference, copy or clone as allowed by the capability queries in #60).

**Rationale.** Subtyping interacts with variance, layout (arena field offsets), ownership and drop.
Without it, assignability is type equality, which keeps inference (section 5) simple and matches how
typeck already works.

**Rejected.**
- Class inheritance / structural subtyping: needs variance rules and a uniform object layout, and fights
  arena allocation by value.
- Implicit `&T` to `T` (auto-deref on assignment): hides moves and copies, which the ownership model
  must keep visible.

**Consequences.** Assignability is `ty_a == ty_b` after substitution (sole exception: the `T` to `ArenaRef<T>`
creation in section 3). Method lookup does not walk a
class hierarchy. Dynamic dispatch, if ever wanted, arrives as trait objects (#69).

**Depends on.** #55, #60, #69.

## 2. Variance: invariant everywhere in v1

**Decision.** Every type constructor is invariant in each of its parameters: generic parameters,
`ArenaRef<T>`, `&T`, `Vec<T>`, `[T; N]`, `Range<T>`, and function types. There is no way to declare variance.
Changing this requires a new RFC (see #69).

**Rationale.** Without subtyping (section 1) variance has nothing to act on except lifetimes/regions,
which are decided in [RFC 0003](0003-borrows-regions-generics.md) (#61). Invariance is the only choice that is sound without
that machinery.

**Rejected.**
- Covariant `&T` / `Vec<T>`: only meaningful with subtyping or regions; unsound for mutable containers.
- Per-parameter variance annotations: surface area with no user in v1.

**Consequences.** `Vec<A>` and `Vec<B>` are unrelated types for any `A != B`. No variance
computation pass is needed in HIR.

**Depends on.** #43, #45, #61, #69.

## 3. Nullability

**Decision (revised by #54).**
- `T?` is **sugar for `Option<T>`**: one type, one mechanism. `TyData::Nullable` is gone; `TyCtx::nullable(T)`
  builds `Option<T>` from the prelude's `Option` (`src/prelude.rs`), and `is_nullable` / `base` recognise it.
  This replaces the original decision (a distinct constructor, #33), which existed only to avoid blocking
  nullability on ADTs; with enums (#49-#53) that reason is gone.
- **`T??` is `Option<Option<T>>`** and is accepted: `Some(None)` and `None` stay distinguishable, and a
  generic `T?` instantiated with `T = U?` is no longer an error. The `NestedNullable` diagnostics are gone.
- `ArenaRef<T>` remains a separate type with its own absence (a null handle) and is **not** an `Option`. `ArenaRef<T>`
  and `Option<ArenaRef<T>>` convert explicitly only (`optionFromRef` / `optionToRef`).
- `T` to `T?` still needs `Some(..)` (`val a: i32? = 5` is rejected), and no implicit coercion is added in any
  direction.
- **One exception, kept permanently as a deliberate shorthand:** in checking mode, a value of class type `T` where `ArenaRef<T>` is
  expected is wrapped in a ref creation (`check_managed_ref`, `src/typeck/expr/mod.rs`; e.g.
  `val r: ArenaRef<Node> = Node("live")`, used across `programs/*/managed_refs`). It is an allocation into
  a managed arena driven by the expected type, not subtyping: it never applies in synthesis mode, never
  to `T?` or `Option<T>`, and never in the other direction. No new coercion may be added without an RFC.

**Rationale.** A second, special nullable mechanism next to `Option<T>` mixes concepts and doubles the
rules (patterns, exhaustiveness, ownership, codegen). Making `T?` the enum removes the special cases.
The cost is representation: a nullable is an arena slot instead of an inline `{ i1, T }` / null pointer;
a niche optimisation on `Option` is a possible later layout change that needs no language change.

**Rejected.**
- `T?` as a distinct constructor next to `Option<T>` (the original decision): two mechanisms for one idea.
- Collapse `T??` to `T?`: loses information; `Some(None)` vs `None` become indistinguishable.
- Implicit `T` to `T?` widening everywhere: the compiler accepts `T` where `T?` is expected only
  through explicit `Some` / `None` expressions; this RFC does not widen that.

**Consequences.** `is_presence_capable` (nullable or `ArenaRef<T>`) remains a representation query, not a
subtyping relation. A generic signature that mentions `T?` can be instantiated with a nullable type (it
nests). Existing `check_fail` diagnostics that spelled "nullable of nullable" are now positive tests.

**Depends on.** #33, #54, and the nullability/ADT work (#49).

## 4. Generics: monomorphization only

**Decision.** Generic items are compiled by **monomorphization**: one specialised copy per distinct set of
concrete type arguments. There is no dictionary passing and no boxed/erased representation.
A generic body is **type-checked once**, against its declared bounds, not once per instantiation.
It is **ownership-checked once, before monomorphization, conservatively**: a parameter `T` is treated as
move-only with no known capabilities unless a bound says otherwise, so a generic body that passes
cannot fail ownership checks for any instantiation.

**Rationale.** Layout and region handling in Bork are known statically; monomorphization gives direct
calls and by-value layout with no runtime representation of types. Checking once against bounds gives
errors at the definition, not at some distant use.

**Rejected.**
- Dictionary passing / type erasure: needs uniform boxed values; conflicts with arena by-value layout.
- Check-per-instantiation (C++ templates style): errors appear at use sites and depend on the caller.
- Ownership-check after monomorphization: accepts generic code that breaks for some instantiations.

**Consequences.** Binary size grows with instantiation count; a later pass may dedupe identical
instances. `Vec<T>` becomes an ordinary generic class once #45 and #68 land; the vec design spec's
"no general generics" non-goal ends then. Recursive generic layout is validated at declaration (#45).

**Ownership contract.** The precise typeck / ownership / region contract is RFC #30 (TS-P0-03); the
conservative pre-mono check is implemented in #46. If #30 disagrees with the rule above ("`T` is
move-only without bounds"), #30 wins and this section is amended.

**Depends on.** #30, #34, #42, #43, #44, #45, #46, #47, #48, #60, #68.

## 5. Inference scope: bidirectional with local unification

**Decision.** Type inference is **bidirectional** (synthesize / check) plus **unification of inference
variables local to one function body**. Every item signature (function parameters and return, class fields,
constants) is **explicit**. There is no inference across item boundaries.

**Rationale.** This is what typeck does today (`expected: Option<&Ty>` passed down) and it extends
naturally to generics via local inference variables (#38, #39). Explicit item signatures keep
checking modular and make incremental/LSP re-checking cheap.

**Implementation (#38).** `src/infer` holds `InferCtxt`: union-find over `TyData::Infer` variables of kind
General / Int / Float (literals), `unify` (Array, Func, Ref, ManagedRef, Vec, Range, Nullable; `Error` absorbs),
an occurs check, snapshots with `rollback_to`/`commit`, and `resolve_shallow`/`resolve`. A failed `unify` leaves
the context unchanged. Failures are a structured `TypeError` (mismatch, occurs, arity, kind, nested nullable)
that callers turn into spanned diagnostics. It is not called by typeck yet (#39, #40).

**Rejected.**
- Whole-program Hindley-Milner: non-local errors, defeats modular checking.
- Inferring return types of items: makes signatures depend on bodies, breaks recursion and forward use.

**Consequences.** Local variables may omit their type; `[]` and `None` without an annotation get an
inference variable resolved by later uses in the same body (#40). Inference variables never escape a
body; unresolved ones are an error (#41), not a silent `Unknown`.

**Depends on.** #38, #39, #40, #41.

**Implementation (#39).** `typeck::expr` exposes `synthesize(expr)` and `check(expr, expected)`; the
mode of every `Expr` kind is listed in the module doc of `src/typeck/expr/mod.rs`. A synthesized
expression met with an expected type is compared by its caller through `Env::mismatch`, the single
place that words `X has type A, expected B`. Accepted programs are unchanged; `src/infer` is wired in
by #40.

## 6. Identity: `DefId` / `TyId` in a side interner

**Decision.** Definitions are identified by `DefId` (an index into a definition table) and types by `TyId`
(an index into a canonical type interner). Both live in a **side table owned by the compilation
session**. They are never tied to arena allocation, region lifetimes or addresses of compiler data.
`TyKind::Named(String)` is replaced by a `DefId` reference. Equal types intern to the same `TyId`.

**Rationale.** Type identity must outlive any user-program arena notion, be cheap to compare and hash,
and be stable under renaming and module moves.

**Rejected.**
- Names as identity (today's `Named(String)`): breaks with modules, generics and shadowing.
- Pointer identity into an arena: couples type lifetime to allocation and blocks serialization/debug tooling.

**Implementation (#32).** `src/ty` holds `TyId`, `TyData` and the `TyCtx` hash-consing interner, and the
constructors and queries every pass uses. `T?` is `Nullable(TyId)` (#33; `T??` is rejected, `Error?` is `Error`), `Error` replaces `Unknown`,
`Param(ParamIdx)` / `Infer(InferVar)` are `u32` newtypes for generics (Phase 3), `String` is its own variant (it has no `DefId`), and a class is `Class(DefId)`. Ids are only comparable within one `TyCtx`.

**Folding, printing, signatures (#34).** `TypeVisitor`/`TypeFolder`, `subst` (`Param(i)` to `args[i]`; an
instantiation that would make `T??` is an error, `Error?` stays `Error`), `normalize` (identity today: ids from
`TyCtx` are already canonical), `TyCtx::display` (`(i32)->i32` without spaces) and `FnSig<T>`. Typeck (#36) checks in `TyId`/`DefId`: signatures are `FnSigs` keyed by `DefId`, `ClassTable` is keyed by class `DefId`, and `lower_type` interns through `TyCtx`. `builtins::signatures` builds `FnSig<TyId>` directly.

**Consequences.** Typeck (#36) and every consumer (#37: sema, escape, memory, region_walk, codegen gate and the
LLVM backend, builtins, constants, the LSP) use `TyId` through the `TyCtx` that `frontend::CheckResult` keeps; the
legacy `hir::Ty` tree is gone (`hir::Prim` stays). The golden HIR-type snapshot
(`tests/golden/hir_types.txt`) prints names via `TyCtx::display`, not ids.

**Depends on.** #31, #32, #33, #35, #36, #37.

## 7. Numeric policy: no implicit coercion

**Decision.**
- There is **no implicit numeric conversion** between typed values: `i32` to `i64`, integer to float,
  signed to unsigned all require an explicit conversion.
- A literal takes the **expected type** when one is available and it is a compatible numeric type.
  Otherwise an integer literal defaults to **`i32`** and a float literal to **`f64`**.
- In a binary operation a literal adopts its peer operand's type; two typed operands must be equal.
- A literal that does not fit its resulting type is an error. (**New rule, not current behaviour:** no
  range check exists today; the owning phase adds it and re-blesses any affected diagnostics.)

**Rationale.** This documents what `src/typeck/expr/mod.rs` and `binary.rs` already do, and fixes it as the
contract before inference variables arrive (#38). Once they do, a literal without an expected type gets
an integer (or float) inference variable that any use in the same body may fix, e.g.
`val x = 5` then `takes_i64(x)` makes `x: i64`; if nothing fixes it, it defaults to `i32` / `f64` at the
end of the body (#40).

**Rejected.**
- Implicit widening (`i32` to `i64`): hides cost and overflow semantics, adds a second compatibility relation.
- Literal types chosen from outside the enclosing body: non-local, conflicts with section 5.

**Consequences.** Mixed-width arithmetic needs explicit conversions; an explicit conversion syntax does not
exist yet and is owned by #40. The range check may break corpus programs that rely on silent truncation
(today `val c: u8 = 300` is accepted); the owning phase must run the corpus and re-bless.

**Depends on.** #38, #39, #40.

## Migration impact on the current `TyKind`

This RFC adds no `TyKind` variants itself. Follow-up issues change representation (`Named(String)` to a
`DefId`, `Unknown` split into error/infer kinds, `nullable` made first-class). Any change to the variants in `hir::TyKind` or `ast::Type` must update
`docs/type-system/inventory.md`, which `inventory_mentions_every_variant` enforces.

## Open questions

- Explicit numeric conversion syntax (`as`, `i64(x)`, methods) is not chosen here (section 7).

## Reviewer checklist

- [ ] Each of the 7 sections states a decision, rationale and rejected alternatives.
- [ ] Section 3 rejects `T??` and keeps `T?`, `ArenaRef<T>`, `Option<T>` as explicit conversions only.
- [ ] Section 3's `T` to `ArenaRef<T>` creation is accepted as the only implicit conversion.
- [ ] Section 7 defaults literals to `i32` / `f64` and marks the range check as new.
- [ ] Section 4's supersession of "no general generics" is accepted.
- [ ] Downstream issues are linked to the sections they depend on (see PR description).

**Implementation (#40).** An unannotated `val`/`var` whose initializer is a bare literal gets an Int/Float inference variable (`Env::infcx`, one per function body). `Env::same`/`Env::mismatch` unify; `check_function` defaults the remaining variables once (`InferCtxt::default_literals`) and rewrites all HIR types with `hir::resolve_types`. `None`, `[]` and arithmetic results are not variables yet.

**Implementation (#41).** Typeck asserts (debug) that no inference variable survives into HIR types. `None` without an annotation reports a fix hint. General variables for `None`/`[]` are deferred: only literal variables exist, and they always default, so the "unresolved variable" error cannot fire yet.

**Implementation (#42).** Syntax only: `Function`/`Class` carry `generics`, `Type::Named` carries `args`, `Expr::Call` carries `type_args`. Expression-position arguments use turbofish (`::<`) to avoid the `a < b > (c)` ambiguity. Typeck reports generic syntax as unsupported.

**Implementation (#43).** `lower_type` takes a type-parameter scope; `FnSig.generics`, `HirFunction.generics` and `HirClass.generics` hold parameter names (`Param(i)` indexes them, owner class first). Declarations are validated in `typeck/generics.rs`. Unused parameters are not reported. Generic bodies and instantiation are #44.

**Implementation (#44).** Top-level generic functions are checked with `Param` opaque (`Env::tparams`); calls instantiate `FnSig` through `subst` with General variables (or explicit `::<..>` arguments), recorded in `Env::pending` and reported when still unbound at the end of the body. `codegen_gate` rejects generic functions until monomorphization.

**Implementation (#45).** `TyData::Class(DefId, Vec<TyId>)` carries the type arguments (empty for a plain class); `subst`/`unify`/`TypeFolder` reach into them. Field and method types are written over `Param` and substituted per receiver (`Env::member_ty`); constructors and methods instantiate with `General` variables (`fresh_params`, reported through `Env::pending`). `validate_owned_layouts` walks instantiations from each class definition (params as leaves) with a depth cap and reports the cycle path. `codegen_gate` rejects generic classes until monomorphization.

**Implementation (#46).** Sema already treated an opaque `T` as move-only (an AST named type is never Copy, and locals of type `T` fall to `Unknown`); #46 pins that with tests. The gap was `escape`: it asks `uses_arena_storage`, which is false for `Param`, so `return move x` on a `T` passed although it is rejected for `String`. `escape` now judges a `Param` as its most restrictive instance (`Escape::maybe_arena`, `TyCtx::has_param`, so `ArenaRef<T>` and `Vec<T>` count too). `tests/generic_ownership.rs` is the differential test (pre-mono accepted implies accepted for `i32`, `String`, a class, `ArenaRef<Class>`).

**Implementation (#47).** `mono::monomorphize` specialises the program reachable from `main`. An instance is `(function, type arguments)`, named `id<i32>` / `Pair.first<i32,String>` (the printer output without spaces); a non-generic function keeps its name. Call-site arguments are not stored in HIR: they are recovered by matching the generic signature against the callee's resolved type (`mono::bind`), and a type parameter that appears in no parameter or return type is reported ("not determined by its signature"). Bodies are clones with `subst` applied through `hir::rewrite`; classes used with arguments become `HirClass` instances (`Pair<i32,String>`) and `ObjectConstruct`/`ObjectField` are renamed to them. Polymorphic recursion is caught by capping the depth of type arguments at 32, the one user-facing diagnostic a post-mono pass emits. The sema root of each generic function is cloned and relabelled per instance, `number_nodes` renumbers the whole result, then escape and the memory plan run per instance. `frontend::check` is unchanged and `bork build` still rejects generics until TS-P3-07 consumes the result.

**Implementation (#48).** `bork build` runs `mono::monomorphize` on the checked program and feeds codegen the `Mono` result (HIR, report and memory plan together, since node ids are renumbered); `frontend::check` and the LSP are unchanged. `codegen_gate` lost its two generic rejections and now sees concrete HIR. Class layouts are keyed by the instance name `mono` gives the `HirClass` (`Pair<i32,String>`); the four places that derived a class name from a type (`emit_field_assign`, the sink choice in `managed_ref.rs`, the debug `Ref` payload and object types) go through `mono::class_instance_name` so the two cannot diverge. There is no per-class glue (drops are registered per slot), so instances need none. Two checker gaps surfaced by the integration programs were fixed on the way: builtin overloads (`println(p.b)`) now look through a bound inference variable, and an object whose class arguments are still variables unifies with the `ArenaRef<Class<..>>` it is stored into.

**Implementation (#53).** `when` over patterns is lowered by `match_emit.rs` through the region walk's `RegionVisitor::match_expr`: scrutinee once, then per arm a test chain (variant tag, literals, nested payload patterns) and a `MatchArm` region. Bindings borrow from the matched slot; a `Ref` payload binds as a counted copy (typeck) and its arm pushes an arena to release it in. `Some`/`None` patterns and `when` over `Ref`/nullable values are gated.

**Implementation (#54, part 1).** `Some` / `None` stop being keywords. The parser reads them as names and maps a bare `None` / a one-argument `Some(e)` to the existing nullable nodes; typeck then resolves them by the expected type: an enum that has a variant of that name makes them that variant, otherwise they keep the `T?` / `ArenaRef<T>` meaning. `Option` and `Result` are prelude enums (`src/prelude.rs`), numbered after the user's items and kept out of the span index. The three types stay distinct and no coercion is added; the conversions are prelude functions. Making `T?` plain sugar for `Option<T>` (so this section's "distinct types" rule is lifted) is a later step.

**Implementation (#54, part 2).** `T?` is `Option<T>`: `TyData::Nullable`, `NestedNullable` and the inline `{ i1, T }` / null-pointer representation are removed. The prelude's `Option` is always added (`src/prelude.rs`); `TyCtx` remembers its `DefId` and `nullable` / `is_nullable` / `base` are defined in terms of it. `Some(e)` / `None` resolve to the enum's variants unless a `ArenaRef<T>` is expected. Codegen builds a nullable through `build_enum_slot` (the same slot as any enum, `src/codegen/llvm/nullable.rs`), so `when` over a `T?` works with the #53 lowering. Moving a `T?` copies the slot and its payload into the sink arena.

**Implementation (#145).** `lower_type` exempts a type parameter from the `Ref` target and `Vec` element rules ("checked at instantiation"), but nothing checked it then, so `ArenaRef<i32>` and `Vec<P>` could reach LLVM through a generic call. The rules now live on `TyCtx` (`managed_ref_target_ok`, `vec_elem_message`, `ill_formed`) and `mono` applies `ill_formed` to every instantiated type, signature, body and class field, reporting at the call that requested the instance. `mono::check_instances` is the user-facing half of `monomorphize` (collection plus class instances, no planning) and `frontend::check` runs it on a copy of the type context for programs that contain generics, so `bork check` and the LSP agree with `bork build` about phantom parameters, polymorphic recursion and ill-formed instances. Codegen resolves a class by name through `Codegen::class_by_name` / `class_field_name` and reports a missing layout instead of panicking.

**Implementation (#54, part 3).** `Expr::when` still parses `Some(x)` then `None` as `if val` (the parser has no types); `check_presence` turns it back into a plain `when` (`Expr::Match` semantics) when the value is not a `Ref` but an enum with `Some` / `None` variants, so arm order no longer matters over `Option` / `T?`. The same rewrite lets `if val x = opt { .. } else { .. }` read an `Option`; without an `else` it is still rejected. The ownership walk still reports these regions as `IfValSome` / `IfValNone`, so `RegionSite::MatchArm` accepts those labels. `ArenaRef<T>` is unchanged; `optionFromRef` / `optionToRef` remain the only bridge.

**Implementation (#55, #56, #57).** `trait` and `impl Trait for Type` are declarations (`Program::{traits, impls}`, `DefKind::{Trait, TraitMethod, Impl, ImplMethod}`); `typeck/traits.rs` lowers trait signatures with `Self` as `Param(0)` (then the trait's parameters, then the method's) and checks each impl against them after `subst`. Impl self types are classes and enums only, and impl bodies are not type-checked until a call can reach them (#58). `T: A + B<i32>` and `where` on functions, methods and impls become `FnSig::predicates` (`Predicate`/`TraitRef`, substituted like parameter types); class, enum and trait parameters take no bounds yet. A call registers its callee's predicates as `Obligation`s in `InferCtxt` (rolled back with snapshots); `typeck/solve.rs` decides them from the function's own bounds (type parameters) or the impl table (classes and enums), turns an impl's bounds into nested obligations (depth cap 32), waits on unbound variables and reports what is left at the end of the body. `typeck/coherence.rs` rejects an impl whose header unifies with an earlier impl of the same trait, ignoring bounds; the later impl is dropped from the table so the solver never sees an overlap.

**Implementation (#58).** `x.m()` tries an inherent method, then a trait method (`typeck/expr/method.rs`): for a type parameter from its bounds in `Env::param_env`, for a class or enum from the impls whose header unifies with the receiver. The result is an ordinary `Call` of the callee `Trait.m` (receiver `&Self` first) plus a registered obligation `Self: Trait<args>`. Impl bodies are type-checked (`Owner::Impl`) as `HirFunction`s named `Trait@<impl index>.<m>` (generics = the impl's, then the method's); sema adds one root per impl method and takes a trait call's modes from the trait declaration. `HirProgram::{traits, impls}` carry the signatures; `mono::Collector::resolve_trait_call` binds `Self` and the trait arguments from the concrete call type, finds the one impl that fits and requests its instance, so no `Trait.m` call survives monomorphization and codegen is unchanged. A trait argument or impl parameter that no type in the call determines is reported like any undetermined type parameter.

