# RFC 0007: Closures as Fn traits, and their native lowering (TS-P8-01e, issue #277)

- **Status:** Partly implemented (section 8 says which steps).
- **Date:** 2026-11-18 (updated after implementation, 2026-11-19)
- **Issue:** #277 (part of #68)
- **Builds on:** [RFC 0002](0002-ownership-typeck-contract.md) section 3 (Copy and drop), [RFC 0003](0003-borrows-regions-generics.md) (regions, borrows), [RFC 0004](0004-borrow-carrying-types.md) (view types), [RFC 0006](0006-mir.md) section 3.10 (the closures note this RFC answers).
- **Related:** #276 (Vec/Range as prelude intrinsic classes, the pattern used for `Fn*`), #220 (MIR-D).

## 1. Motivation

Before this RFC a closure was only a trailing closure after a call: `p.apply(2) { v -> v + 1 }`, or `move (a, b) { x -> ... }`. Typeck checked it inline against the last parameter's `TyData::Func` and then dropped it: HIR kept only `has_trailing_closure`. MIR build answered `Unsupported(Capability::Closure)` and a call through a `Func` value answered `Capability::IndirectCall`. So no program with a closure compiled to a binary, and a generic function could not say "give me something callable".

This RFC fixes the model so the pieces could be built in order: closure body kept in HIR, a closure type, `Fn`/`FnMut`/`FnOnce` bounds, native codegen.

## 2. Goals, non-goals

**Goals.** Closures are first-class values. A closure expression can stand alone (`val f = { a, b -> a + b }`), be stored in a `val`/`var`, be passed, and be returned. A `Func`-typed parameter can be called. A generic parameter can be bounded `F: Fn(A) -> R` (and `FnMut`, `FnOnce`). No written lifetimes (RFC 0004 section 2 still holds).

**Non-goals (v1).**
- No recursion through closures (a closure cannot name itself).
- No change to the existing spelling of capture lists: `move (a, b) { ... }`, and an omitted list means "free variables".
- No new arrow-lambda syntax.

**Syntax.** The braces form of the trailing closure also works as an expression: `{ a, b -> body }` and `move (n) { a -> body }`. The parser tells a closure from a plain block by the `->` after the parameter list; the standalone form always has the `->` (`{ -> 1 }` for no parameters), because a bare `move { ... }` is already a `move` block statement. The trailing form `f(x) { a -> ... }` stays as sugar for passing the closure as the last argument.

First-class is split by ownership, as everywhere else in Bork (section 5): a `move` closure owns its captures and can go anywhere a value can. A plain closure borrows its captures, so it is a view (RFC 0004) and stays where views stay.

## 3. Types

**3.1 The closure type.** Each closure expression gets its own type `TyData::Closure { id, params, ret, captures }`. It is created by typeck, never written by users, and prints as `closure#N(params)->ret`. `captures` holds the types of the outer bindings the body uses, so substitution in a generic body reaches them. The closure's kind (`Fn`, `FnMut`, `FnOnce`) and whether it is `move` live in a table on `TyCtx` indexed by `id`. Users name a closure's type through `Func` (3.2) or a generic bound (3.3).

**3.2 Coercion.** `Closure` unifies with `TyData::Func { params, ret, kind }` when the signatures match and the closure's kind is at most the `Func`'s. `Func` is the written type of any callable value: `(A) -> R` is `Fn`, `FnMut(A) -> R` and `FnOnce(A) -> R` are the weaker kinds (the grammar accepts only those two names in type position). A closure that assigns to a capture therefore needs `FnMut(..) -> R` to be stored in a `val`, returned or passed as a value; `Func` types of different kinds do not unify yet (no `Fn` -> `FnMut` conversion). Calling a captured or locally aliased callable (`val alias = captured`) makes the calling closure at least as strong as the callee's kind. So does calling a callable that a field of a captured object holds, also through an alias (`val g = k.on`): the object is captured, and an `FnMut` in it is written.

A `Ref` or `ArenaRef` that the closure opens itself is different: `if val x = r { x.on(1) }` writes through the reference, as `x.n = 1` does, and not to the capture `r`. That call alone leaves the closure an `Fn` (D-M4-2); its other captures decide its kind as ever. A view that was opened outside is a capture like any other, for a call and for a write.

**3.3 `Fn`, `FnMut`, `FnOnce`.** Prelude traits declared in `src/prelude/fn.bork` as `trait Fn<A> {}` (the grammar has no `intrinsic trait`; `intrinsic` only precedes `class` and `fun`), loaded by name like `vec.bork`. `TyCtx` finds them by name. The bound syntax is `F: Fn(i32) -> i32`; the parser desugars it to `Fn<(i32) -> i32>`: one argument that is a `Func` type (Bork has no tuple type). There is no `Output` projection; the return type is part of that argument. There are no user impls: the solver (`typeck/solve.rs`) has built-in rules.
- A closure or `Func` type implements an `Fn*` trait for its own signature, if its kind allows it. **Kind inference** (`typeck/captures.rs`, run on the closure's HIR body): the body only reads its captures → `Fn`; it assigns to a capture, or calls a mutating `Vec` method on it → `FnMut`; it moves a capture out → `FnOnce`. `Fn ⊂ FnMut ⊂ FnOnce`: a closure satisfies a bound of its own kind or a weaker one, and the diagnostic names why a stronger closure is rejected.
- A `Func` value has the kind written in its type (`Fn` for a plain `(A) -> R`).
- A parameter `f: F` with `F: Fn(A) -> R` is callable, also with a trailing closure; the signature is read from the bound.
- Matching is by trait name. A program's own trait called `Fn` would get the built-in rules (the prelude chunk is skipped then); give it a prelude-origin check if that ever happens.
- Handing a captured `FnMut` on (`apply(f)`, `val g = f`) moves it out, so the closure that does it is `FnOnce`; one that only calls it is `FnMut`. A generic closure that captured a `T` by value may run again, so on the instance where `T` is an `FnMut` its body must not move it (`mono::affinity`). The same holds for any closure without `move (..)` that only borrows the capture, also an `FnOnce`: hand the value in as a parameter of the closure instead.

**3.4 Copy and drop (RFC 0002 section 3).** A closure is never Copy. A `move` closure owns its captures: it needs drop exactly when one of them does. A plain closure owns nothing. There is no drop-glue pointer in the environment (an earlier draft had one): an owned capture is copied into the environment's arena, which frees it with the arena, and what needs more than that is in 6.5.

**3.5 One owner of an `FnOnce` and of an `FnMut`.** Both have one owner. Every use of the name as a value moves it (`val g = f`, a bare `g = f`, an argument, a return, a capture that takes it): no second use, none after a branch that moved it, none in a loop around it, and a `var` does not come back by an assignment. They differ in the call: a call of an `FnOnce` moves the name too, a call of an `FnMut` leaves it, so an `FnMut` is called as often as wanted by its owner. `Fn` values have no state of their own and are not restricted. It makes no difference how the type of the name was found: written down, inferred, or known on the instance of a generic function only.

- **Views (`#583`).** A plain closure that only calls or reads an `FnMut` borrows it. From then on the binding cannot be moved until it goes out of scope, also when the closure is already dead, was made in one branch, or was only passed to a call: `apply() { -> t() }` lends `t`, and `val u = t` after it is refused. The rule is about the binding, not the name, and does not follow control flow. It is for `FnMut` alone: a `&FnOnce` cannot be called, and a plain closure that calls an `FnOnce` takes it. A parameter bounded `F: FnMut` is judged on the generic body. A bare `T` cannot be called there, so a view of it gives nobody a way to call it, and an instance that would move an `FnMut` out of a closure that may run again is refused (3.3).
- **Wrapping does not split it.** A closure that moves an `FnMut` on is `FnOnce`, one that calls it is `FnMut`, and a `move` closure takes it over, so no wrapper gives a second owner.
- Why: `move` of a closure copies its environment when the destination may outlive the source (`#583`). With one owner nothing observes whether it was copied, wherever arenas are placed.

## 4. HIR

The closure body stays in HIR as `HirExprKind::Closure { params, body, is_move, captures, kind }`; `captures` and `kind` are computed right after the body is checked (`typeck/captures.rs`, a scan of the HIR). `Call.has_trailing_closure` became `Call.trailing: Option<Box<HirExpr>>`. `number_nodes`, `rewrite` and `resolve_types` handle the node. Sema's `"Closure"` region label is unchanged; `RegionSite::Closure` and `region_walk.rs` keep matching by the label prefix, so the arena report goldens did not move.

Sema still computes free variables and the loop-move ban on the AST (`sema/free_vars.rs`, `loop_move_ban`): that code needs sema's own binding state (moved, Copy), which HIR does not carry. The HIR scan is a second, independent computation used for the type's captures and the kind. Moving sema onto HIR is not part of this RFC.

shortcut: the HIR scan applies shadowing in declaration order and ends a `val` at its block. A name bound by a pattern, a `for` or a presence binding shadows the outer one to the end of the enclosing block, not just of its arm or loop body.

After monomorphization the node is gone: `mono/lift.rs` turns each closure into a function (6.2) and the expression into `HirExprKind::MakeClosure { function, captures, modes, is_move }`. Typeck never produces `MakeClosure`.

## 5. Captures, regions and escape

- **`move (caps)`** moves each non-Copy capture into the closure and copies each Copy one. The source binding is dead afterwards (as for any `move`). An explicit list names exactly the outer bindings the body uses: a name the body uses but the list lacks, or a listed binding the body never uses, is an error (`check_capture_list`). An omitted list means the bindings the body uses.
- **Plain closure** captures by view (this is a *lifetime/type* statement, `stores_borrow` / INV-C1: the closure may not outlive its captured bindings). How each variable's value enters the environment is specified separately in section 6.2 — it is *not* one uniform rule across `Fn`, `FnMut`, and `FnOnce`.
- **Five things that are kept apart** (`#558`, `#555`):
  1. **Call contract** (`ClosureKind`: `Fn` | `FnMut` | `FnOnce`) — governs call multiplicity, bounds, and coercions only.
  2. **Per-variable capture mode** (`ByValue` | `ByAddress` | `InPlace`, per capture) — how the closure body accesses that variable.
  3. **Ownership operation on capture** — bitwise copy (primitives), borrowed handle copy (`ByValue` of a handle with no `ref_clone` / `ref_register_drop`), frame address + `capture_home` (`ByAddress`), direct managed-ref clone+store+register (`owned_refs[i] == true` only for direct `Ref<T>`/`ArenaRef<T>` in `InPlace`), or value move/materialize (`copy_value_into` for `String`, arrays, `Vec`, objects, enums, `Option<ArenaRef<T>>`). Physical `InPlace` layout alone is *not* proof of ownership transfer.
  4. **Call ownership effects** (`CallEffects`) — whether a call consumes its callee/receiver and each argument's ownership mode. Type-substitution-dependent effects must be qualified per monomorphized instance or follow a sound parametric contract (`bork check` == `bork build`).
  5. **Physical environment layout** (LLVM struct `[code, copy_glue, CLOSURE_ENV_ARENA, slots..., homes...]`).
  - **D1 (per-variable modes):** plain `Fn` reads via `ByValue`; plain `FnMut` reads and writes via `ByAddress` (preserving existing program semantics); mixed plain `FnOnce` uses `ByValue` for read-only captures, `ByAddress` for mutated-only captures, and `InPlace` (own) for actually moved captures (a variable that is both mutated and moved is `InPlace` — its updates live in the closure's owned slot and do not reach the caller).
- **An `FnOnce` in a container** (D2, D3, D-M4-1, D-M4-4). An object, an enum or a `T?` may hold an `FnOnce`, and it cannot be taken out again: not by a call (`k.o()`, `this.o()`, `o()`, `h.k.o()`), a read (`val g = k.o`, `r?.o`, `return this.o`), `!!`, `?:`, or a pattern that binds it by value (`when (make()) { E.A(g) => .. }`, a `for` over an iterator of them). `val j = k` makes an alias of an object without `move`, and a read leaves the closure in its place, so the owner of a name proves nothing about what the object holds.
- **An `FnMut` in a container** (`#583`). An object, an enum or a `T?` may hold one, and it cannot be read out, for the same reason: `val g = h.cb`, `!!`, `?:` and a pattern that binds it by value are refused. The one difference is a direct call of a field, `h.cb()`, `this.cb()`, `cb()` in a method and `h.k.cb()`, which leaves it where it is. An alias of the object (`val j = h`) sees the same closure and the same state: the object owns it and is never copied. `Vec`, `Buf`, `SegBuf` and `SegVec` hold `Fn` elements only: an element is reached by reading it out.
  - Legal: building the container, writing the field, reading what is beside it, copying or comparing the container (`h.o == None`), and looking at the value (`when e { E.A(g) => .. }` binds a `&FnOnce`, which cannot be called). A pattern that is a name alone binds the whole value: `when (move f) { g => { g() } }` moves `f`, and `when f { .. }` looks at it.
  - There is no exception for a container that was made on the spot (`when (E.A(f)) ..`): it would be one of syntax, and the caller has `f` in hand.
  - The rule asks for the type on the instance (`HirExpr::owner_takes`), so a generic getter is refused for an `FnOnce` or an `FnMut` and for nothing else. A method that hands out such a field (`fun get(): FnMut() -> i32 { return this.o }`) is refused whether or not it is called.
  - *After the MVP:* a type that holds an `FnOnce` by value could itself have one owner. Then `k.o()` could use up `k`. That takes a query for what a type holds, a difference between the receiver of a read and a value, and changes to sema, `mono::affinity`, the capture modes and MIR. It is a plan of its own.
- **Move closure.** `stores_borrow` is true only if one of its captures stores a borrow, so it is an ordinary owned value. Its environment goes to the arena of the expression that builds it: the result sink for a returned closure (`return move (..) {..}`), the current region otherwise (a temporary in a loop does not accumulate in the caller's arena).
- **Region.** The closure gets the region sema already opens (`open_move` / `open_ordinary`).
- **Type arguments.** A closure passed for a type parameter (`F: Fn`) is exempt from "a type argument cannot store a borrow" (`first_borrow_arg`): it lives for the call. Returning such a generic value is not checked yet.
- **Storing.** A view closure is rejected as a `var` initializer, as the value of an assignment to a variable, array element or field, as a constructor argument, and, with its own message, as a returned value (`check_return`). A view is recognised by its type (`Closure` with a borrowed capture) or, because an annotation such as `val h: () -> i32 = { -> n }` turns the type into a plain `Func`, by a binding flag (`Binding::view_closure`) that follows the name through `val g = h` and `move h`. Found by testing: before this rule `keep = { -> n }` inside an inner block compiled and called into a dead stack slot.
- **Not checked yet.** Once a view closure is passed as a `Func`-typed parameter, the callee sees only `Func` and may store it. Returning a local `val` that holds a `move` closure is rejected by the escape check ("bytes live in an inner region"); `return move (..) {..}` works.

## 6. MIR and codegen

**6.1 Value.** `Rvalue::Closure { function, captures: Vec<Operand>, modes, owned_refs, arena }`, with one mode for each capture. `arena` holds the environment. `TermKind::CallClosure { callee, args, hidden, dest, target }` calls through a closure value and replaces the `IndirectCall` rejection for closures; `IndirectCall` stays for unknown non-closure callees.

**6.2 Body.** Mono lifts every closure into an ordinary function `outer$closureN(captures..., params...)` (`mono/lift.rs`), after specialisation, so a closure inside a generic function is lifted once per instance. Each lifted closure gets its own report root (the sema `"Closure"` node is detached from its parent and relabelled), so the function/root 1:1 invariant of mono and MIR build holds and neither MIR build nor codegen needed a second kind of body. A trailing closure becomes the last argument of its call. The lifted function records `env_params` (how many leading parameters are captures) and `env_modes`, one for each (D1 in section 5):
- `ByValue`: a shallow copy made when the closure is built, reloaded on each call. A capture that is only read, unless the closure is an `FnMut`.
- `ByAddress`: the environment holds the outer variable's address, so assignments reach the variable. A capture that a plain closure writes, and every capture of a plain `FnMut`.
- `InPlace`: the environment owns the value and the body updates it there. Every capture of a `move` closure, and one that a plain closure moves out.

The environment parameter replaces the captures in the LLVM signature; the prologue loads them (or takes their address) from it.

An environment with a `ByAddress` capture is a view and has no `closure_copy_glue`. That does not excuse it from releasing its `InPlace` captures: whether an environment can be copied and what it has to destroy are two questions.

**6.3 Layout.** A closure value is one pointer to the environment `{ code pointer, captures... }`. With no captures it is a constant global, so it may outlive any region. After the head (code pointer, copy glue, the environment's own arena) come the captures, and for each `ByAddress` capture whose value does not carry its arena (a `Ref`, a `String`, an array, a callable) the arena of the captured variable (`home`). The layout is private to the closure's own body; the call ABI does not see it. A call loads the code pointer from the environment and passes the environment as the first non-hidden argument. Functions that return a `Func` use the result-sink ABI (`uses_arena_storage` is true for function types).

**6.4 Calls.** A call through a `Func` or closure value becomes `CallClosure`. A generic `F: Fn` is monomorphized per closure type (`apply<closure#0(i32)->i32>`), so it is a call through the environment, not a direct call.

**6.5 Owned captures.** `Capability::Closure` is gone. A closure owns its `InPlace` captures:
- a `String`, array, `Vec` or nullable is copied into the environment's arena (`materialize`); a `Vec<Ref>` keeps its own drop glue;
- a `Ref` is cloned into the environment by `RefOp::Store`'s protocol and its slot registered for release (`Rvalue::Closure.owned_refs`); the lifted body does not register its capture parameters;
- an object or enum is a handle to memory its original arena frees; a returned closure holding one is rejected by the escape check;
- `FnOnce` bodies use `CaptureMode::InPlace`: moving a `Ref` out nulls the environment's slot, so the registered release does not run twice, and a closure that is never called releases it with its arena;
  this holds for the captures that are moved out, not for the closure: what an `FnOnce` only reads or writes is taken as in 6.2. `owned_refs` marks a direct `Ref<T>` or `ArenaRef<T>` only; an `Option<ArenaRef<T>>`, a `Vec<Ref<T>>`, an object, an enum and an array have drop glue of their own;
- a closure assigned to an existing `var` puts its environment in the region the variable was declared in (a closure value does not name an arena). Inside a closure body that writes a variable it captured by address, or holds in its own environment, that arena is the variable's `home`, not a region of the body (#565); the MIR verifier checks it from the capture modes and the statements of the body.

## 7. Invariants

- INV-C1: a plain closure with a capture is a view (`stores_borrow`), and the view checks reject returning it. A `move` closure is a view only if a capture is.
- INV-C1b: a `Func`-typed parameter may be handed a view closure, so the callee treats it as one: it cannot return it, store it, or pick it through `if`/`when`; the last expression of a closure body is checked like an explicit `return`. Calling it is fine.
- INV-C2: a lifted function's capture parameters equal the closure's `captures` (same order), and the `MakeClosure` operand count equals `env_params`; codegen's `supported` check rejects a mismatch.
- INV-C3 (changed): the closure type's captures equal what the HIR scan found; the old AST `free_vars` is independent and unchanged.
- INV-C4: a lifted closure function has the same report root as its closure node (checked by mono: closures and report nodes must match in number).
- **Captures one by one (`#558`):**
  - INV-C5 (copyability vs destruction): omitting `closure_copy_glue` because an environment holds a `ByAddress` capture does **not** waive accounting, slot zeroing, or destruction of any `InPlace` element in the same environment. `ByValue` borrowed handle copies must remain bounded by the captured source's lifetime.
  - INV-C6 (direct managed-ref `owned_refs`): `owned_refs[i] == true` iff `modes[i] == InPlace` and `tcx.is_managed_ref(capture_ty[i])` (direct `Ref<T>` / `ArenaRef<T>` only; `Option<ArenaRef<T>>`, `Vec<Ref<T>>`, objects, enums, and arrays have `owned_refs[i] == false`).
  - INV-C7 (monomorphization): per-variable capture modes and ownership operations remain valid for ownership and lease verification after monomorphization and are checked again there.
- **One call of an `FnOnce` (`#555`):**
  - INV-C8 (owner, front end): a bare `FnOnce` value comes only from a closure, a coercion, the result of a call, the move of a name, or a pattern that is a name alone. sema checks the names of a body, `mono::affinity` those of an instance.
  - INV-C9 (container, front end): no expression takes an `FnOnce` out of an object, an enum or a `T?` (section 5). An alias of the container is no way out.
  - INV-C10 (MIR verifier): MIR is checked for INV-C8 and INV-C9 without a word from the type checker. No operand gives an owned `FnOnce` from a projection, whether it says copy or move; a `&FnOnce` is not called and flows into no owner; and what an arm of a `Match` binds is moved, and assigned, on the edge to that arm alone.
- **One owner of an `FnMut` (`#583`), front end only:**
  - INV-C11: a use of an `FnMut` name as a value moves it; a call does not. A binding a plain closure borrows is not moved afterwards (sema, `EnvBinding::viewed`). On instances `mono::affinity` checks the names, with the contract of the binding deciding whether a call uses it up.
  - INV-C12: no expression takes an `FnMut` out of an object, an enum or a `T?`, a direct field call excepted; no `Vec` or buffer holds one. The MIR verifier does not check INV-C11 or INV-C12. The memory safety of a copied environment does not depend on them, only the meaning of a program does.

## 8. Implementation status

| Step | State |
|---|---|
| Parser: closure expression | done |
| HIR keeps the body | done |
| `Closure` type, coercion to `Func` | done |
| `Fn`/`FnMut`/`FnOnce`, bound syntax, kind inference | done |
| Captures on the type; view rule; return rejected | done |
| Mono lifting | done |
| MIR `Rvalue::Closure`, `CallClosure`; LLVM lowering | done |
| `FnMut` (by address and in place), returned `move` closures, `String` and copy-array captures | done |
| Objects, `Ref`, `Vec`, nullable captures; `FnOnce` | done (6.5) |
| Delete `Capability::Closure` | done |
| Plain closure stored in `var`/field/element/constructor rejected | done |
| A mode for each capture (`#558`) | done |
| An `FnOnce` runs once: names, arguments, containers, inferred types (`#555`) | done |
| `Func` parameter that stores its argument | open, untested |
| Sema `free_vars` on HIR | dropped (section 4) |
| `language.md`, `memory-model.md`, `type-system/inventory.md` | done |

## 9. Test matrix

Programs under `programs/build/closures/`: trailing closure with a capture, closure in a `val`, `F: Fn` bound, `FnMut` counter and bound, `move` closure returned (adder), `move` counter (own state), `String` capture returned, a returned `String` capture that outlives its frame. Owned captures: `move_ref_capture`, `move_vec_capture`, `move_nullable_capture`, `move_object_capture`, `move_assigned_to_outer_var`, `owned_values_with_refs`, `fnonce_moves_object`, `fnonce_ref_released_once`. Unit tests: `src/typeck/tests/closures.rs` (signature from annotation, argument, bound, kind mismatch, captures, view returned), `src/mono/tests.rs` (lifting, nesting), `tests/parser.rs`.

`programs/check_fail/closures/`: move of an outer name inside a loop, view closure stored in a `var`, view closure returned, `FnMut` closure for an `Fn` bound.

`FnOnce` and captures: `tests/closure_captures.rs` (modes, `FnMut` behind a `Ref`), `tests/m3_fnonce_call_effects.rs` (names, written down and inferred), `tests/fnonce_fields.rs` (containers), `src/mir/tests/fnonce.rs` (the verifier alone), and `docs/mir/data/551/fnonce.py`, which runs every way to hold an `FnOnce` against every use of it.

Still to add: closure over a `&rw` capture while the owner is used, a callee that stores its `Func` parameter.

## 10. Risks

- The `"Closure"` label is the only tie between HIR sites and sema arena nodes. Lifting depends on the report's closure nodes appearing in the same post-order as the HIR closures; a mismatch is an internal error.
- Capture by address (`FnMut`) points into the caller's frame. It is safe because a plain closure with captures cannot be returned or stored beyond its region; the checks cover return, `var`, field, array element and constructor argument, but not a `Func` parameter that stores its argument (section 5).
- `uses_arena_storage` is true for every function type, so any function returning a closure takes a result sink, whether or not the closure captures anything.
- Distinguishing a closure from a block by `->` must not change how existing blocks parse (`braces_without_arrow_stay_blocks`, the golden corpus).

## 11. Mapping to issues

#277 covers the table in section 8. Follow-ups: owned captures with drop registration and `FnOnce` (then removing `Capability::Closure`), closures in fields and `Vec`s, recursion through closures.

## MVP Limitation: Reassigned Callable Local Variables in Closure Bodies (D-M3-7)

Inside a closure body, `captures::analyze` tracks callable local aliases with an `O(1)`-sized lattice (`Local` / `Field` / `Ambiguous`, keyed by lexical binding identity `LocalId`, never by an unbounded alias set or alias graph). Only tracked callable alias sources (`Local` bindings, outer `Field` projections, and straight-line overwrites from a tracked alias to an untracked non-closure expression) enter this lattice. Reassigning a closure-local `var` of tracked callable alias provenance to a different callable source inside a branch (`if`/`when`), loop (`for`/`while`), short-circuit RHS (`&&`/`||`/`?:`), or nested plain closure marks that binding `Ambiguous` (sticky on that surviving `LocalId`). Binding another alias such as `h` from an ambiguous `g` propagates `Ambiguous` without diagnosing at the assignment; a later checked use (calling `h`, passing it as a value, storing it in a container/field, returning it, or moving it into a `move` closure) produces the diagnostic. Reassignments between fresh closure expressions are not marked `Ambiguous` because their bodies are walked directly by `captures::analyze`. Assignments to bindings that outlive a nested plain block persist after block exit (only lexical `name -> LocalId` shadows are restored). Immutable `val` bindings, shadowed inner bindings, and non-callable `var`s are unaffected.

**Future removal condition:** Once the MVP arena and adaptive-reference optimization passes establish path-sensitive callable effect summaries, this conservative fail-closed restriction may be relaxed without introducing a general runtime or compile-time alias graph.
