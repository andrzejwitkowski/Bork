# Buf<T> + `unsafe` prelude prototype (#285 step 1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a prelude-only `unsafe` keyword, a bounds-checked `Buf<T>` buffer type with `arenaOf(this)`, and prove them with an internal prelude `Stack<T>`; `Vec` stays untouched.

**Architecture:** `unsafe` mirrors how `intrinsic` is gated today: the grammar accepts it, `parse_indexed` (user source) rejects it, `parse_unnumbered` (prelude) allows it. `Buf<T>` is a new `intrinsic class` lang item, a fat handle `{ptr, cap}`; its primitives are builtins that typeck only accepts inside an `unsafe` context. `Stack<T>` is a prelude chunk written in Bork on those primitives.

**Tech Stack:** Rust, LALRPOP (`src/parser.lalrpop`), LLVM codegen (`src/codegen/llvm`), `.bork` corpus in `programs/`.

**Spec:** the #285 grilling session (decisions below in Global Constraints); issue text of #285, step 1.

## Global Constraints

- Scope is step 1 only. No change to `Vec`, `VecOp`, `bork_vec_drop_refs`, the 32-byte Vec header, `pop`, escape/plan rules, `impl Trait for Vec`.
- `unsafe fun` and `unsafe { }` both exist. `unsafe` is legal only in prelude source; user source gets the error text `` `unsafe` is only allowed in the prelude `` (same shape as the `intrinsic` error in `src/lib.rs`).
- Primitives (camelCase, like `stringFromUtf8`): `bufAlloc(arena, cap)`, `slotLoad(buf, i)`, `slotStore(buf, i, v)`, `bufGrow(buf, newCap)`, `abort()`, `arenaOf(this)`. Callable only inside `unsafe`.
- `Buf<T>` = fat handle (ptr + cap), no arena header. `bufGrow` = alloc new + copy; no `bork_arena_grow`; old buffer stays until the arena dies.
- `slotLoad` / `slotStore` outside `0..cap` call `abort()`.
- Odd `this.field` / `other.field` reads (same class) become supported in MIR; writes through `other.field` stay as they are.
- Existing goldens must not change: `mir_layout`, `mono_instances`, `memory_plan`, `arena_report`, `hir_types`.
- Test runs: follow `AGENTS.md` (throttled, `LD_LIBRARY_PATH`, narrow targets, never the whole suite in the foreground).

## Review Focus

- A user program that names `unsafe` anywhere (fn, block, identifier-like use) must fail with the prelude-only error, not a parse panic. Pinned in Task 1.
- A user program calling `slotLoad`/`bufAlloc`/`arenaOf`/`abort` with no `unsafe` must be rejected; one inside a user-written `unsafe` is already rejected by Task 1. Pinned in Task 3.
- `slotLoad(buf, -1)` and `slotLoad(buf, cap)` both abort (negative index, not only too large). Pinned in Task 4.
- `bufGrow` to a smaller or equal cap must not truncate or write out of bounds; define it as abort. Pinned in Task 4.
- `Stack<T>` with zero pushes, and a push exactly at cap (the grow boundary). Pinned in Task 5.
- A program that does not mention `Stack` must not pull the chunk in (goldens stay identical). Pinned in Task 5.

---

### Task 1: `unsafe` keyword, prelude-only

**Files:**
- Modify: `src/parser.lalrpop` (token `"unsafe"`, productions `unsafe fun` and `unsafe { }`), `src/ast.rs` (flag on `Function`, expression/statement node for the block), `src/lib.rs:61-67` (reject in `parse_indexed`), `src/ast_number.rs` and any exhaustive AST/HIR walkers the compiler points out.
- Test: `src/lib.rs` (`intrinsic_syntax_tests` neighbour), `tests/parser.rs`, `programs/check_fail/unsafe/` (new dir).

**Interfaces:**
- Produces: `Function.unsafe_: bool`; an AST block variant carrying `unsafe`; HIR keeps an `in_unsafe` signal that typeck (Task 3) can query per expression.

- [ ] **Step 1: Write failing tests.** `unsafe_fun_and_block_parse_only_unnumbered` (prelude parse OK for `unsafe fun f() {}` and `fun f() { unsafe { } }`); `user_source_rejects_unsafe` (both forms, via `parse`, error contains "only allowed in the prelude"); `programs/check_fail/unsafe/user_unsafe_block.bork` with `// diag: only allowed in the prelude`.
- [ ] **Step 2: Run** `cargo test --lib unsafe` and `cargo test --test parser`; expect FAIL (unknown token).
- [ ] **Step 3: Implement** the grammar and AST, then the user-source rejection next to the `intrinsic` check. Thread the new node through numbering and every exhaustive match the compiler flags; lowering to HIR treats the block as a plain block that sets the unsafe context.
- [ ] **Step 4: Run** the same commands plus `cargo test --test programs -- check_fail` (narrow); expect PASS.
- [ ] **Step 5: Commit** `feat: prelude-only unsafe keyword (#285)`.

### Task 2: `this.field` / `other.field` reads in MIR

**Files:**
- Modify: `src/mir/build/place.rs:109-114` (`field` returns `FieldAccess` for any name but `length`), possibly `src/mir/build/expr.rs:167`.
- Test: `tests/mir_build.rs`, `programs/build/methods/field_read_through_this.bork`.

**Interfaces:**
- Produces: MIR place projection for a named field of a class value, usable on `this` and on a same-class parameter. Task 5 uses `this.field` reads.

- [ ] **Step 1: Spike (no code):** run a program using `this.n` and `other.n` in a method and record which stage rejects it (typeck vs MIR `FieldAccess`). Put the result in the commit message.
- [ ] **Step 2: Write failing tests:** `programs/build/methods/field_read_through_this.bork` (`class Counter { n: i32; fun twice(): i32 { return this.n + this.n } fun sum(other: &Counter): i32 { return this.n + other.n } }`, `// exit:` the sum) and a `mir_build` test that the body builds without `Capability::FieldAccess`.
- [ ] **Step 3: Run** `cargo test --test mir_build field_read` and `cargo test --test programs -- field_read`; expect FAIL.
- [ ] **Step 4: Implement** the field read in `field()` for non-`length` names by projecting the class field place (reuse how bare `n` reads inside methods are lowered); keep `safe` (`?.`) behaviour and the `length` path as is.
- [ ] **Step 5: Run** the same commands; expect PASS. Then `cargo test --test mir_golden --test mir_layout_golden`; expect no golden change.
- [ ] **Step 6: Commit** `feat: lower this.field and other.field reads (#285)`.

### Task 3: `Buf<T>` type and unsafe-only primitives (typeck)

**Files:**
- Modify: `src/prelude/` (new `buf.bork`: `intrinsic class Buf<T> {}`, registered as a chunk in `src/prelude.rs` `CHUNKS`), `src/defs.rs` (`LangItem::Buf`, `ALL`, `from_name`), `src/builtins.rs` (`Builtin::{BufAlloc, SlotLoad, SlotStore, BufGrow, Abort, ArenaOf}`, `resolve`, `hover_doc`), `src/typeck/expr/call.rs` (signatures, unsafe-context check).
- Test: `src/typeck/tests/` (new `buf.rs`), `programs/check_fail/unsafe/`.

**Interfaces:**
- Produces (signatures, as typeck sees them): `bufAlloc<T>(a: Arena, cap: i32): Buf<T>`, `slotLoad<T>(b: &Buf<T>, i: i32): T`, `slotStore<T>(b: &Buf<T>, i: i32, v: T)`, `bufGrow<T>(b: &Buf<T>, newCap: i32): Buf<T>`, `abort()`, `arenaOf(this): Arena`. `Arena` is an opaque prelude-visible type; `Buf` has a `cap()` read for Stack.
- Errors: using any of these outside `unsafe` gives `` `<name>` requires an `unsafe` context ``.

- [ ] **Step 1: Write failing tests:** typeck test that a prelude snippet using `slotLoad` inside `unsafe { }` checks; one outside `unsafe` fails with the message above; check_fail program `programs/check_fail/unsafe/primitive_outside_unsafe.bork` expecting `// diag: only allowed in the prelude` (user cannot reach it anyway) — and a typeck-level test that a user program naming `Buf` without the prelude chunk does not break `LangItem` counts (`intrinsic_list_matches_builtins` in `src/defs.rs`).
- [ ] **Step 2: Run** `cargo test --lib buf` and `cargo test --lib defs`; expect FAIL.
- [ ] **Step 3: Implement** the lang item, builtins and typeck rules. Decide how `Arena` is typed (smallest option: a primitive type only nameable in the prelude) and record it in the commit message.
- [ ] **Step 4: Run** the same commands; expect PASS. Run `cargo test --test hir_types_golden`; expect unchanged.
- [ ] **Step 5: Commit** `feat: Buf<T> and unsafe-only primitives, typeck (#285)`.

### Task 4: MIR and LLVM lowering of the primitives

**Files:**
- Modify: `src/mir/body.rs` / `src/mir/build/expr.rs` (new rvalues or ops for alloc/load/store/grow/abort/arena-of), `src/mir/verify.rs`, `src/mir/print.rs`, `src/mir/capability.rs` (only if a new capability is needed), `src/codegen/llvm/` (new `buf.rs` next to `vec/`), `crates/bork_runtime` only if an abort or alloc entry point is missing (reuse the arena allocator and `bork_ref_store_take` shapes already there).
- Test: `tests/mir_build.rs`, `tests/build.rs`, `programs/build/buf/` (new dir).

**Interfaces:**
- Consumes: Task 3 signatures.
- Produces: runtime behaviour — `Buf` is `{ptr, cap}`; `slotLoad`/`slotStore` branch to `abort()` when `i < 0 || i >= cap`; `bufGrow` with `newCap <= cap` aborts, otherwise allocs in the buffer's arena and copies `cap` slots.

- [ ] **Step 1: Write failing tests** as unsafe-using prelude snippets compiled through a test-only hook (check how `tests/build.rs` injects prelude source; if none, add the primitives' exercise through Task 5's `Stack` and keep only MIR-shape tests here): MIR test that `slotLoad` lowers to a bounds check plus load; build tests `programs/build/buf/oob_load_aborts.bork`, `oob_negative_aborts.bork`, `grow_smaller_aborts.bork` with `// exit:` the abort code (pick the code `abort()` uses; make it one documented value).
- [ ] **Step 2: Run** `cargo test --test mir_build buf` and `cargo test --test programs -- buf`; expect FAIL.
- [ ] **Step 3: Implement** lowering and codegen; keep it additive (no edits to `vec/`). Verify every new MIR node in `verify.rs`.
- [ ] **Step 4: Run** the same commands with `LD_LIBRARY_PATH` and `clang` on `PATH`; expect PASS.
- [ ] **Step 5: Commit** `feat: lower Buf<T> primitives with bounds checks (#285)`.

### Task 5: `Stack<T>` prelude class and acceptance

**Files:**
- Create: `src/prelude/stack.bork`; modify `src/prelude.rs` (`CHUNKS`: names `["Stack"]`, `needs` the `Buf` chunk, not in `ALWAYS_FROM`).
- Test: `programs/build/buf/stack_push_grow_get.bork`, `programs/build/buf/stack_empty.bork`, `programs/check_fail/unsafe/user_calls_slot_load.bork`.

**Interfaces:**
- Consumes: Tasks 1–4.
- Produces: `class Stack<T> { buf: Buf<T>; n: i32 }` with `push(v: T)`, `get(i: i32): T`, `len(): i32`; `push` grows by doubling via `bufGrow(this.buf, ...)` with the arena from `arenaOf(this)`; `get` checks `i < this.n` before `slotLoad`. Marked internal with a comment; step 2 of #285 replaces it.

- [ ] **Step 1: Write failing tests:** `stack_push_grow_get.bork` (push 0..20 across the initial cap, sum via `get`, `// exit:` the sum); `stack_empty.bork` (`len() == 0`, no `get`); `user_calls_slot_load.bork` expecting the prelude-only error.
- [ ] **Step 2: Run** `cargo test --test programs -- stack`; expect FAIL (no `Stack`).
- [ ] **Step 3: Write `stack.bork`** with `unsafe { }` blocks around primitive calls; wire the chunk.
- [ ] **Step 4: Run** `cargo test --test programs -- buf stack`; expect PASS.
- [ ] **Step 5: Golden check (throttled, background, per `AGENTS.md`):** `cargo test -j1 --features codegen --test mir_layout_golden --test mono_instances_golden --test memory_plan_golden --test arena_report_golden --test hir_types_golden -- --test-threads=1 > <log> 2>&1 &`; expect all PASS with no golden file diff (`git status tests/golden` clean).
- [ ] **Step 6: Commit** `feat: internal Stack<T> on Buf<T> (#285)`.

## Self-review notes

- Spec coverage: Q2/Q6/Q7 → Task 1; Q3 `arenaOf` and Q4/Q5/Q9 `Buf` → Tasks 3–4; Q8 abort → Task 4; Q10 → Task 5; Q11 → Task 2; Q12 points 1–4 → Tasks 1/3, 5, 4, 5 step 5.
- Named choices left to the implementer and recorded in commits: how `Arena` is typed (Task 3), abort exit code (Task 4).
- Known soft spot: Task 4 test injection of prelude-only code has no confirmed hook; fall back to testing through `Stack` (Task 5) if none exists.
