# RFC 0002: typeck / ownership / region contract and compiler invariants (TS-P0-03, issue #30)

- **Status:** Proposed
- **Date:** 2026-10-18
- **Issue:** #30 (epic: core-types, Phase 0)
- **Baseline:** [`docs/type-system/inventory.md`](../type-system/inventory.md) (#28) and [RFC 0001](0001-type-system-core.md) (#29).
- **Confirms RFC 0001 section 4:** generic bodies are type-checked and ownership-checked once, before monomorphization, with an opaque `T` treated as move-only. This RFC adds what must wait for concrete types and who reports errors there.

Generic syntax in the examples below is illustrative. Bork has no generics yet (#42).

## 1. Motivation and current pipeline

Three things make the ownership contract urgent:

1. Monomorphization (RFC 0001 section 4) gives several instances the same spans, while side tables are keyed by `Span`.
2. Copy and borrow logic is written more than once, in different type systems.
3. No cross-pass assumption is numbered, so no `debug_assert!` can cite one (there are none in the compiler today).

The pipeline as it is today (`src/frontend.rs`, `check`):

1. `parse`
2. `typeck::check_with_members` returns `typeck::Typeck { hir, node_tys, members, option_if_vals, effects, diagnostics, tcx }`, where `effects: OwnershipEffects` holds the settled call classifications (`INV-12`).
3. `sema::analyze_with_effects(&program, node_tys, members, option_if_vals, effects, &tcx)` walks the **AST** again (not HIR) using those matching `typeck` results and `OwnershipEffects` to build the `ArenaReport`. Standalone callers that do not already hold `typeck` outputs call `sema::analyze(&program)`. The legacy `analyze_with_node_tys` and `analyze_with_members` wrappers were removed because passing empty `OwnershipEffects` violates `walk_call`'s single-source-of-truth `CallEntry` invariant (`INV-12` / `INV-3.5a`). Typeck types reach `sema` through `NodeTypes` (keyed by `AstId`) and `hir_to_ast` (`src/sema/walk.rs`).
4. Everything below runs only with zero diagnostics so far:
   `hoist::annotate` (mutates HIR), `escape::check_function`, `memory::plan`, `region_walk::stamp_codegen_push` (mutates `ArenaNode.codegen_push`)
5. `codegen_gate::gate` runs inside `codegen::build_with_options` (`src/codegen/mod.rs:56`) and in the LSP (`src/lsp.rs:178`), not in the frontend.
6. `llvm::emit_module(hir, report, memory_plan)`

## 2. Fact dimensions

Each dimension is a separate question with one owner. Code must not answer one by asking another.

| Dimension | Question |
|---|---|
| identity | Which type is this, which definition? |
| ownership | How is this value used here: move, copy, promote, borrow, share, ref-move, ref-copy (`UseKind`)? |
| copyability | Can a value of this type be duplicated bitwise? |
| handle clone | Can a `ArenaRef<T>` handle be duplicated, with what refcount effect? |
| borrow permission | May a `&T` be created, stored, returned, or moved? |
| needs-drop | Does destroying a value run code (drop glue)? |
| layout | Size, alignment, field offsets, nullable representation. |
| region | Which arena does an allocation live in, and which arena tree node is it in? |
| sink / result ownership | Does a call result get allocated into the caller's sink arena? |

## 3. Contract table

"Target" is what this RFC decides. "Today" lists the current producers, with duplicates called out. Issue numbers were checked against the epic.

| Fact | Target producer | Consumers | Today | Removed by |
|---|---|---|---|---|
| identity, per-expression type | typeck, into HIR | sema, escape, memory, codegen | HIR `ty`; `NodeTypes` keyed by `AstId` (3 write sites: `typeck/stmt/mod.rs:133`, `stmt/assign.rs:132`, `expr/control.rs:146`) read only by sema | #35, #36, #37 |
| copyability | one capability query (`is_copy`) | typeck, mono, codegen | `TyCtx::is_trivially_copy` (`src/ty/caps.rs`, #60); the AST twin `ast::Type::is_copy` (`src/ast.rs`) stays until #37 and is pinned to it by `sema/tests/caps.rs`; codegen (`llvm/presence.rs`) calls the same query; `typeck/expr/pat.rs` adds a pattern binding-mode rule (`unit` binds by borrow) on top | #37 (AST twin) |
| ownership (`UseKind`), pre-mono | typeck | sema (consume), escape, codegen, region_walk, hoist, gate | typeck writes down what the program asks for (`check_ident`), and decides what that does to a reference once the body's types are solved (`settle_body`, #541); sema **recomputes** it from AST types (`sema/policy.rs:14-43`, `walk.rs:673,757,891`); `Ownership` (`sema/report.rs:7`) is read only by `dump.rs` and `lsp.rs` | #37, #46 |
| ownership (`UseKind`), post-mono | monomorphizer (#47), via the same capability query | escape sink check, memory, codegen | `HirExpr::settle_use`, the function typeck uses, on every use of an instance (#541) | #47, #60 |
| handle clone / `Ref` move or copy | typeck picks `RefMove` / `RefCopy` / `RefCreate`; strength is a runtime fact | codegen (`llvm/managed_ref.rs`), runtime (`RefHandle`, `classify_internal`) | sema re-decides "managed ref is always shared" (`policy.rs:35,62`) | #37, #62 |
| borrow permission, type-shape rules | typeck | none (rejects) | no `&T` field (`typeck/mod.rs:172`), no `&T?` (`lower.rs:94`), ref param must be `val` (`mod.rs:353`), no assign through borrow (`stmt/assign.rs:173-188`) | stays |
| borrow permission, flow rules | ownership pass (sema) | none (rejects) | moving a borrow (`policy.rs:77`); `var` bound to a borrow is checked in **both** `typeck/stmt/mod.rs:117` and `sema/walk.rs:143` | #37 (delete one) |
| escape of references | ownership/escape pre-mono | none (rejects) | "returning a reference" (`escape.rs:127`), guard escape (`escape.rs:427`) | #46 |
| needs-drop | one capability query (`needs_drop`) | codegen, memory | `TyCaps::needs_drop` (`src/ty/caps.rs`) is defined and tested but not called yet (first caller: #62 drop glue); ownership clone/drop decisions in codegen use `is_handle_clone`, while shape-dependent store, move, and arena-selection paths use `is_managed_ref` | #60, #62 |
| layout | one layout query over concrete types | codegen, memory | `Codegen::basic_type` (`llvm/context.rs:103-133`), `array/layout.rs`, `vec/layout.rs`; typeck checks only recursive owned layout (`typeck/mod.rs:383`) | #66 |
| region tree | sema | memory, region_walk, codegen | `ArenaReport` built from AST; matched to HIR by walk order and labels (`region_walk.rs:32-45,206-246`); `peel_blocks` written twice (`sema/mod.rs:21`, `hir/mod.rs:314`) | #35 (NodeId); #74 (`peel_blocks`) |
| sink / result ownership | one query (`owns_result`) | escape, memory, region_emit, call_abi | `Ty::owns_result` is the one definition (`region_emit`, `memory`, `escape`); `call_abi` widens it with `uses_arena_storage` for the ABI; `escape.rs` stays a standalone HIR pass sharing `peel_to_body` and `owns_result` | #77 |
| `codegen_push` | `region_walk::stamp_codegen_push` | codegen schedule | mutates `ArenaNode` in place | per-instance table, #47 |
| allocation plan | `memory::plan` | codegen | keyed by `NodeId` (`memory.rs:26-44`, `expression_origins` too; slice 1 of #35); a record allocation without a span is still a planner error (`memory.rs:133`) | #35 |
| codegen support | `codegen_gate` | codegen | filter over HIR; not a source of semantic facts | #67 |

Per-pass rules that follow from the table:

- **Post-mono producers.** The monomorphizer produces the post-mono `UseKind` by calling the same capability query as typeck. It is a separate row so it is not a second copy of the logic.
- **What is asked for, and what it does (#541).** What an ownership operation is asked to do has to be kept until the type is known that decides how it is done. `check_ident` sees types that may still be inference variables or type parameters, so it only records the
  request: a read, `move`, `promote`, `&`. `HirExpr::settle_use` turns a read of a reference into `RefCopy` and a `move` or `promote` of one into `RefMove`; `settle_body` calls it when the body's variables are solved, and the monomorphizer when an instance has its types. A type
  parameter, an unknown type and any other type leave the request as it is. A decided use stays, so asking again changes nothing, and `&` is never changed.
- **`escape` is split in two.** The user-facing rules (returned references, guard escape) run pre-mono and treat an opaque `T` conservatively. The sink-placement consistency check runs post-mono and can only raise an ICE.
- **`memory::plan` diagnostics** become ICE-only post-mono.
- **The gate is a stated exception** (see section 4): codegen-support limitations are reported at the instantiation site, with a note on the parameter. They are not language errors and shrink as #67 lands.
- **`stamp_codegen_push`** needs a per-instance copy of the region tree, keyed by `(InstanceId, NodeId)`.

## 4. Generics: pre-mono vs post-mono

**Decision.** Typeck and the ownership pass run once on the generic body. An opaque `T` is:

- move-only, never copy;
- possibly droppable, so the check assumes it may need to be dropped;
- not handle-clonable, unless a bound grants it (#56, #60).

A body accepted this way cannot fail ownership for any instantiation (INV-10).

**Waits for concrete types (post-mono):**

- layout and nullable representation (`T?` storage);
- `needs_drop` and drop glue (#62);
- `Ref` clone and drop glue;
- sink / result ownership (`owns_result`);
- `codegen_push` and the per-instance region tree;
- the memory plan and allocation sites;
- the codegen gate.

**Post-mono passes produce no user diagnostics** (INV-2b). A failure there is an internal compiler error. The one exception is the gate, which reports at the instantiation site.

**Refinement never rejects.** A `T`-typed use is stored pre-mono as `Move`. At mono it may refine to `Copy` (for `i32`) or `RefMove` (for `ArenaRef<Node>`). Refinement can only change how the use is lowered, never turn an accepted body into a rejected one.

**Examples (illustrative syntax):**

1. `fun id<T>(x: T): T { return x }` passes pre-mono (one move). Instantiating with `i32` or `ArenaRef<Node>` needs no further check.
2. `fun dup<T>(x: T): Pair<T> { return Pair(x, x) }` is rejected at the definition: `x` is moved twice and `T` has no `Copy` bound. It is rejected even if every call site uses `i32`.
3. `Vec<T>.push` instantiated with `T = i32` vs `T = ArenaRef<Node>`: ownership is identical pre-mono. Drop glue differs only post-mono (nothing vs a registered ref drop).
4. `fun first<T>(v: Vec<T>): T?` instantiated with a class `T` that the gate cannot yet lower as nullable: reported at the instantiation site, under the gate exception, with a note pointing at `T`. It is not a language error.

**Rejected.**

- Ownership checking after mono: accepts generic code that breaks for some instantiations (RFC 0001 section 4).
- Post-mono user diagnostics from `memory::plan` or `escape`: errors would depend on the caller.

**Depends on.** #46, #47, #60, #62.

## 5. Stable identity: `NodeId`

**Decision.** Every HIR expression, statement and binding gets a `NodeId`, assigned at lowering, dense per item and stored on the node.

- Pre-mono side tables are keyed by `(DefId, NodeId)`.
- Post-mono tables (memory plan, region schedule, `codegen_push`) are keyed by `(InstanceId, NodeId)`.
- `Span` is for diagnostics only.

**Rationale.** `Span` is `{start, end}` (`src/span.rs:4`). Two expressions with the same range collide, and all instances of a generic function share every span.

**Rejected.**

- `(Span, instance)` pairs: still collides within one body.
- Pointer address (what `memory.rs` used before slice 1 of #35): unstable across clones and mono substitution.

Implementation is out of scope (#35).

## 6. Compiler invariants

Each invariant has a number and, where it can be checked, a check site. Tests and `debug_assert!`s cite them as `INV-n`.

| # | Invariant | Holds at | Today |
|---|---|---|---|
| INV-1 | After typeck succeeds, HIR contains no `Unknown` or inference type. **Target**, owned by #33 and #41. | typeck -> sema | Builtin callee idents now carry a function type (`check_builtin_call`, #85). |
| INV-2 | Every HIR expression has a `UseKind` consistent with its type's capabilities (`Copy` implies copyable). Holds after typeck and again after mono. | typeck -> sema; mono -> codegen | For references, `settle_use` establishes it at both points, and the MIR verifier refuses a reference handed on without a lease of its own (RFC 0008 §5.5, #541). Else unchecked. |
| INV-2b | Post-mono passes (escape sink check, memory plan, stamp, codegen) emit no user diagnostics; failure is an ICE. The gate is the exception. | mono -> codegen | `memory::plan` returns diagnostics (`memory.rs:60-68`). |
| INV-3 | A `&T` never appears in a class field, a return type, or a `var` binding, until region parameters exist; the v1 list is [RFC 0003](0003-borrows-regions-generics.md) section 6 (#61). | typeck, escape | One site per rule since #196: fields and enum payloads `typeck/mod.rs`, `var` binding `typeck/stmt/mod.rs`, returns `escape.rs`; `tests/restriction_sites.rs` guards it. |
| INV-4 | No `T??` (RFC 0001 section 3). | type lowering | Unrepresentable today. |
| INV-5 | HIR function and method order matches the sema roots. | typeck -> sema | Count and order are checked in `region_walk::check_roots`; a mismatch is an ICE (#75). |
| INV-6 | Every sema region node matches exactly one HIR region site. Failure is an ICE. | sema -> region_walk | `stamp_codegen_push` and `memory::plan` both report via `WalkError::ice_diagnostic` (#75). |
| INV-7 | Every record allocation has an allocation site in the memory plan. | memory -> codegen | Planner error (`memory.rs:133`), `managed_ref.rs:93`. |
| INV-8 | HIR given to codegen has passed `codegen_gate::gate`. | gate -> codegen | Enforced by call order in `codegen/mod.rs`. |
| INV-9 | The LLVM `Ref` handle struct has the layout of the runtime `RefHandle`. | codegen / runtime | Two hand-written definitions (`llvm/context.rs:151`, `crates/bork_runtime/src/refs.rs:12`); `ref_handle_layout_matches_runtime` asserts size, alignment and offsets (#76). |
| INV-10 | A generic body accepted pre-mono passes ownership for every instance. Checkable: debug builds re-run the ownership check per instance and assert acceptance. | mono | Pre-mono side checked since #46 by `tests/generic_ownership.rs`, which substitutes `i32`, `String`, a class and `ArenaRef<Class>` textually; `mono::monomorphize` (#47) now runs escape and the memory plan on every instance, so a body accepted pre-mono that failed for some instance would surface there as an error. Type-level constraints (`ArenaRef<T>` target, `Vec<T>` element, class fields) are not checked pre-mono: `mono::check_instances` enforces them per reachable instance (#138, #145); bounds on type parameters would move that earlier. |
| INV-11 | Arena and sink are open inside emitted function bodies. | codegen | Asserted ad hoc (`emit_fn.rs:107,114,186,236`, `llvm/arena.rs:68`). |
| INV-12 | What a call calls is decided once, by the scope or by the construct that makes the call, and no type and no later step changes it. | typeck -> everything after | `CallTarget` in `typeck/expr/call.rs` carries it to `build_call`; in HIR `HirExpr::direct_callee` is the one question. `tests/call_targets.rs` compares each program with the one in which the binding has a name of its own (#551). |

### The target of a call (INV-12)

1. A name in a call is a local or a parameter, then a method or a field of the class, then a class, builtin or function of the top level: the order of `docs/language.md`. The first that exists is the target.
2. The type of the target says whether the call is right, never which target it is. A binding that is not callable is an error.
3. An unknown type is no reason to look further. If the type of a binding is still an inference variable, the call is an error that asks for an annotation; typeck does not infer a signature from the arguments.
4. A call the compiler makes (the factory behind `Vec::<T>(..)`, the trait method behind an operator, a method, `this.f(..)` for a bare field) has its target from the construct. A binding with the name of that function is neither called nor captured.
5. Type arguments, the expected result as a hint, the overloads of `print` and `concat`, the borrowed argument of `strongCount` and the arena of a new string or vector belong to the target, so they are asked of it and not of the name.

In HIR the callee of a call through a local has `UseKind::Copy`, as before; `direct_callee` returns `None` for it and for a field. Sema walks the AST and asks its own scope and the members typeck recorded.

### Principles

These are enforced in review and cannot be asserted:

- Every fact in section 2 has exactly one producer (the section 3 table). New code calls the query; it does not re-derive the answer.
- Sema consumes typeck's results. It does not re-derive types or `UseKind` from the AST.
- Walks over the region tree use `region_walk`. A pass does not keep a private copy of the codegen region model.

## 7. Migration

| Duplicate or gap | Removed by |
|---|---|
| `Span`-keyed tables | done in #35: `MemoryPlan` by `hir::NodeId` (slice 1); `NodeTypes`/`MemberResolutions` by `ast::AstId` (slice 2, #103) |
| two `is_copy`, sema re-deriving `UseKind` | #37, #60 |
| pre-mono ownership of generic bodies | #46 |
| mono collector and instance tables | #47 |
| drop and clone glue | #62 |
| type layout | #66 |
| gate modernization | #67 |
| `peel_blocks` written twice | #74 (implement first) |
| `escape` mirroring the codegen region model | #77 (implement last, before #37) |
| `stamp.rs:47` panic vs diagnostic (INV-6) | #75 |
| `Ref` handle layout assertion (INV-9) | #76 |

Implementation order of the hardening issues: #74, then #75, with #76 in parallel, then #77. All four land before #35 and #37.

**Decision (#103).** Sema stays on the AST. `ast_number::number_nodes` runs inside `parse` and gives every AST node that carries a typeck fact (`VarDecl`, assign targets, `Ident`/`Move`/`Promote`/`Field`, methods, every `SpannedName`) an `AstId`; typeck keys `NodeTypes`/`MemberResolutions` by it, and the LSP resolves a position through the `(Span, AstId)` index. `AstId` is a separate type from `hir::NodeId`: the two number different trees at different times. Running sema on HIR was rejected (~1.5k lines match `ast::Stmt/Expr`; HIR has no binding spans). Remaining `Span` uses are diagnostics, `BindingInfo.span` and debug info.

## Open questions

- Should INV-10's per-instance re-check stay in release builds, or debug only?
- Is `Ownership` (`sema/report.rs:7`) kept as a report-only view derived from `UseKind`, or deleted?

## Reviewer checklist

- [ ] The section 3 table gives every fact one target producer and lists its consumers.
- [ ] Section 4 documents the pre-mono vs post-mono split with examples, including the gate exception.
- [ ] Invariants in section 6 are numbered and each says where it is (or will be) checked.
- [ ] Section 5 accepts `NodeId` over `Span` as the key for side tables.
