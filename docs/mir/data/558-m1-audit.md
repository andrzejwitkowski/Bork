# M1 Audit: closure capture & ownership flow (`f95a906`, `#558` / `#555`)

This document records the M1 pre-implementation audit on `origin/main` (`f95a906`, after merging PR `#556`), the MIR verifier boundary table, and the hard work-counter gates required before starting M2 (`#558`). **No compiler behavior is changed in M1.**

## 1. Complete phase-by-phase audit of closure-mode assumptions

Every site on `f95a906` that currently assumes a single `ClosureKind` / `CaptureMode` / `by_ref` per closure:

| Phase | File & line(s) | Current assumption | Required M2 (`#558`) change |
|---|---|---|---|
| Type query | `src/ty/query.rs:623-641` | `closure_capture_kind` / `set_closure_capture_kind` (3rd tuple slot in `closure_kinds`) | Remove (replaced by per-capture modes on HIR/MIR; `INV-2.7`) |
| Typeck env | `src/typeck/env.rs:347-350` | `callable_kinds` returns `(kind, capture_kind)` | Return `ClosureKind` only (or update caller `captures.rs`) |
| Capture analysis | `src/typeck/captures.rs:13, 36-76, 258-262` | Single `capture_kind` for the whole closure; `self.declared.clone()` / `self.aliases.clone()` per block/arm/loop | Compute `CaptureMode` per capture per D1; replace map clones with undo stack |
| Closure creation | `src/typeck/expr/call.rs:548-556` | Passes `is_copy = is_trivially_copy \|\| is_literal_var(Int\|Float)`; writes `capture_kind` | Store per-capture `mode: CaptureMode` in `HirCapture`; drop `set_closure_capture_kind` |
| Call borrow check | `src/typeck/expr/call.rs:341, 765-774` | `check_closure_borrows` reads closure-wide `capture_kind != Fn` | Check per-capture `c.mode == CaptureMode::ByAddress` (keeps `&rw` check on all captures) |
| Typeck unit test | `src/typeck/tests/calls.rs:39` | Reads `HirExprKind::Closure.capture_kind` | Read per-capture modes |
| HIR | `src/hir/mod.rs:172-174, 434-452` | `HirFunction.env_mode: CaptureMode`; `Closure.capture_kind`; `MakeClosure.capture_kind` | `HirCapture.mode`, `HirFunction.env_modes: Vec<CaptureMode>`, `MakeClosure.modes: Vec<CaptureMode>` |
| Typeck stub fn | `src/typeck/mod.rs:520-521` | `env_mode: CaptureMode::ByValue` | `env_modes: Vec::new()` |
| Mono lift | `src/mono/lift.rs:73, 90-108` | Single `match (capture_kind, is_move)` for whole function | Emit `env_modes: Vec<CaptureMode>` parallel to `captures` (`INV-2.1`) |
| MIR body | `src/mir/body.rs:161-164` | `Rvalue::Closure { by_ref: bool, owned_refs: Vec<bool>, .. }` | `modes: Vec<CaptureMode>` + `owned_refs: Vec<bool>` |
| MIR build (expr) | `src/mir/build/expr.rs:50, 326-370` | Single `by_ref` and `owns` for all captures | Per-capture `modes[i]` and `owned_refs[i] = modes[i] == InPlace && is_managed_ref(ty)` |
| MIR build (place) | `src/mir/build/place.rs:312` | Matches `capture_kind: ClosureKind::FnMut, is_move: false` | Match any capture with `modes[i] == CaptureMode::ByAddress` (`note_captured_array`) |
| MIR verify | `src/mir/verify.rs:170, 718-731` | `stmt_takes` checks `owned_refs` only; `flow` checks param count/types only | Enforce `INV-2.1`–`INV-2.3`, `modes` vs callee `env_modes`, `owned_refs` type/mode validity |
| MIR lease | `src/mir/lease.rs:875-899, 1967-1969, 5057-5075` | `captures_handle_by_address`, `only_reads`, `cx.by_address`, single `fixed` flag | Per-capture checks: `modes[i] == ByAddress` / `modes[i] == ByValue` |
| MIR ref expiry | `src/mir/ref_expiry.rs:49` | Reads `owned_refs` | Keep direct-ref check; verify `modes[i] == InPlace` matches `owned_refs[i]` |
| MIR escape | `src/mir/escape.rs:324` | Tracks closure arena depth + store pairs | Verify `ByAddress` captures cannot escape enclosing region |
| MIR print / tests | `src/mir/print.rs:112`, `src/mir/rehome.rs:369`, `src/mir/safepoint.rs:877, 1437, 1509`, `src/mir/tests.rs` | `by_ref: bool` | Update to `modes` |
| LLVM declare | `src/codegen/llvm/declare.rs:24-26` | Uses `env_params` only (1 `env` pointer) | Unchanged (public ABI intact) |
| LLVM supported | `src/codegen/llvm/lower.rs:355-363` | `(f.env_mode == ByAddress) != *by_ref`; checks all captures bare when `*by_ref` | Require `f.env_modes == *modes`; check bare local per `modes[i] == ByAddress` |
| LLVM env type | `src/codegen/llvm/lower.rs:871-884` | Single `by_ref` for all fields and `capture_home` | Per-capture `ptr` vs `basic_type`; trailing `capture_home` only for `ByAddress && is_homed` |
| LLVM prologue | `src/codegen/llvm/lower.rs:891-965` | Mutually exclusive `if ByAddress` / `if InPlace` | Per-capture dispatch: `ByAddress` loads ptr + `capture_home`, `InPlace` GEPs slot + `CLOSURE_ENV_ARENA`, `ByValue` allocas + loads |
| LLVM build env | `src/codegen/llvm/lower.rs:1249-1308` | `if !*by_ref` guards `closure_copy_glue`; `ref_register_drop` runs outside that guard (`1298-1302`) | Guard `closure_copy_glue` with `modes.iter().all(\|m\| *m != ByAddress)`; keep `ref_register_drop` for every `owned_refs[i]` unconditionally (`INV-2.8`) |
| LLVM copy glue | `src/codegen/llvm/value_ops.rs:247-282` | `owned[k]` handles direct `Ref`/`ArenaRef`; `else` calls `copy_value_into` | Unchanged semantics; verify mixed `ByValue` + `InPlace` environments |

Note: `check_closure_borrows` (`src/typeck/expr/call.rs:341, 765`) was discovered during this M1 audit — it was missing from the earlier draft inventory.

## 2. Verification of `INV-2.2` on managed, copied, and nested types

- `is_copy` in `src/typeck/expr/call.rs:548` is `is_trivially_copy(ty) || is_literal_var(Int | Float)`. It does **not** treat `Ref<T>` / `ArenaRef<T>` (`is_handle_clone`) as Copy, so `move r` on a managed ref triggers `InPlace` and `owned_refs[i] = true` (tested by `fnonce_ref_released_once.bork`).
- `supports_nullable_payload` (`src/ty/query.rs:34`) excludes `ArenaRef` and `AdapRef`, so `Option<ArenaRef<T>>` / `Option<Ref<T>>` is an ordinary enum (`is_managed_ref == false`).
- `closure_copy_glue` (`src/codegen/llvm/value_ops.rs:274-282`) uses `owned[k]` solely for direct `Ref<T>` / `ArenaRef<T>` handles (`ref_clone` → `ref_store` → `ref_register_drop`). Containers and aggregates (`Vec<Ref<T>>`, `Option<ArenaRef<T>>`, classes, enums, arrays) have `owned_refs[k] == false` and go through `materialize` / `copy_value_into` and their own drop glue.
- Final `INV-2.2` (in RFC 0007 `INV-C6`): `owned_refs[i] == true` **iff** `modes[i] == InPlace` **and** `tcx.is_managed_ref(capture_ty[i])`.

## 3. MIR verifier boundary table (all 10 negative cases)

| # | Negative case | Enforcing phase | How verified in M2 |
|---|---|---|---|
| 1 | `Own` (`InPlace`) changed to `ByAddress` | `mir/verify.rs` + `lower.rs:357` | Direct mutated-MIR unit test |
| 2 | `ByAddress` changed to `ByValue` | `mir/verify.rs` (compare `modes` against callee `env_modes` / write sites) | Direct mutated-MIR unit test |
| 3 | Missing `RefOp::Clone` before `owned_refs[i] == true` | `mir/verify.rs` (`stmt_takes` requires `Move` from a clone/temp for owned capture) | Direct mutated-MIR unit test |
| 4 | Omitted slot zeroing on moved `InPlace` `Ref` | `codegen/llvm` (IR emission of null store after move); MIR tracks `Move` | Documented boundary + LLVM IR test + runtime lease-audit test |
| 5 | Double release of an `owned` slot | `mir/verify.rs` (double-move / live-temp tracking) | Direct mutated-MIR unit test |
| 6 | Missing required drop (`InPlace` `Ref` with `owned_refs[i] == false`, or missing `ref_register_drop`) | `mir/verify.rs` (mode+type ⇒ `owned_refs`) + `codegen/llvm` (`ref_register_drop` emission) | Direct mutated-MIR test + LLVM IR test (`INV-2.8`) |
| 7 | False `owned_refs[i] == true` (on `i32`, `Node`, `Vec<Ref<Node>>`, `Option<ArenaRef<Node>>`, or non-`InPlace`) | `mir/verify.rs` (`INV-2.2` check) | Direct mutated-MIR unit test |
| 8 | Mode vs capture type/operand mismatch (`ByAddress` on `Const`/`Move` or non-bare) | `mir/verify.rs` + `lower.rs:361` | Direct mutated-MIR unit test |
| 9 | Mode vs callee closure body params (`modes != env_modes`, length/type mismatch) | `mir/verify.rs` (`sums` signature + `env_modes`) + `lower.rs:357` | Direct mutated-MIR unit test |
| 10 | Escape of `ByAddress` closure beyond captured value's lifetime | `typeck` view checks + `mir/escape.rs` | Negative compile tests (return, `var`, field, array elem, ctor) + escape unit test |

## 4. Hard work-counter gates (`N = 100, 1000, 10000`)

Defined *before* M2 implementation. Ratio gate is `count(10000) / count(1000) <= 12` unless explicitly marked as a baseline or output-size exception:

| # | Workload | Counter | Gate |
|---|---|---|---|
| 1 | Single closure with `N` captures | capture-slot visits (`captures`, `lift`, `lower`, `lease`) | Linear in `N` (`10k/1k <= 12`) |
| 2 | `N` independent closures | total visits across all passes | Linear in `N` (`10k/1k <= 12`) |
| 3 | Deeply nested closures | capture scan visits & emitted entries | Linear in **`N + C`** (`C` = emitted capture entries; no hidden `O(N*D)` map cloning) |
| 4 | `N` sequential scopes with bindings | `scope` / `undo` operations in `captures.rs` | Linear in `N` (`10k/1k <= 12`) |
| 5 | Alias chain `a0 -> a1 -> ... -> aN` | alias table writes/lookups | Linear in `N` (`10k/1k <= 12`) |
| 6 | `N` sequential `FnOnce` calls | `sema` state queries (M3) | Linear in `N` (`10k/1k <= 12`) |
| 7 | `CallClosure` with `A = N` args | argument ownership checks (M3) | Linear in `A` (`10k/1k <= 12`) |
| 8 | `N` branches **and** `N` live vars simultaneously | `sema/env.rs` `moved_names` / `restore_moved_flags` / `join_branch_moves` visits | **Pre-existing `main` baseline is $O(L \cdot B)$ (tracked in `#559`).** M2/M3 must add zero regression vs `f95a906` baseline |
| 9 | Loops and nested branches | `lease.rs` fixpoint iteration count + total work | Control gate (not correctness invariant): any iteration increase vs `f95a906` must be explained; total work linear in `N` |
| 10 | Functions without closures (control) | new capture-mode/undo/effect allocations & visits | Exact `0` overhead |

## 5. Pre-existing baseline finding separated from `#558` / `#555`

- **`#559`**: `src/sema/env.rs:48-76` (`moved_names`, `restore_moved_flags`, `join_branch_moves`) scans all `L` live bindings per branch point on `main`, giving $O(L \cdot B)$ ($O(N^2)$ when `L = B = N`). Kept strictly separate from `#558` and `#555`.
