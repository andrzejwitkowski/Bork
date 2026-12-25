# `#558` (M2): per-variable `CaptureMode`, undo stack, and semantic verification

    KEEP
    BASE: f95a906 (origin/main after merging PR #556)
    ABI/RUNTIME: unchanged (`CLOSURE_ENV_HEAD = 3`, `closure_copy_glue` and runtime archive untouched)
    CORPUS: 826 programs: 476 SAME_CODE, 288 SAME_REFUSAL, 62 DIFF_CODE (62/62 identical exit+stdout, 0 mismatches), 0 DIFF
    FNONCE: 840 programs: 10 fixed `#558` cases (`beside a write`: BASE 6 -> NEW 56), 0 LOST, 0 new ways, 172 unchanged KNOWN_555
    MUTATIONS: 7/7 caught (first run 6/7 exposed weak `INV-2.8` IR assertion; tightened to `%env.field`, then both IR and exec caught)
    WORK: exact linear scaling for N=100, 1000, 10000 (control = 0); pre-existing O(L*B) branch-join tracked separately in #559
    SEPARATE: #555 (M3/M4), #559 (sema O(L*B)), #503 (not started)

## Commits

1. `dcd8d94` — M1 semantic contract (`docs/rfcs/0007-closures.md`) and phase audit (`docs/mir/data/558-m1-audit.md`).
2. `e7dc729` — Baseline regression tests (`tests/closure_captures.rs`, 10/13 failing on `f95a906`).
3. `6a63876` — Per-variable `CaptureMode` (D1) + undo stack in `src/typeck/captures.rs` + per-capture `check_closure_borrows`.
4. `f09fa6e` — HIR/mono/MIR/lease/LLVM wiring; removed `capture_kind` and `TyCtx::closure_capture_kind` (`INV-2.7`).
5. `0424cf6` — Semantic MIR verifier (`INV-2.1`–`INV-2.3`, `env_modes`, `ByValue` immutability, `owned_refs`) + mutated-MIR negative tests + `BORK_LEASE_AUDIT=1` across default/`rc-hybrid`/`tracing` + `INV-2.8` IR/exec tests.
6. This commit — Work-counter scalability tests (`N = 100, 1000, 10000`) and this report.

## Invariants (`INV-2.1`–`INV-2.9`)

- `INV-2.1`: `HirCapture.len() == HirFunction.env_modes.len() == env_params == Rvalue::Closure.modes.len() == owned_refs.len()` (enforced in `src/mir/verify.rs`).
- `INV-2.2`: `owned_refs[i] == true` iff `modes[i] == InPlace` and `tcx.is_managed_ref(capture_ty[i])` (direct `Ref<T>` / `ArenaRef<T>`; `Option<ArenaRef<T>>`, `Vec<Ref<T>>`, objects, enums, arrays keep `owned_refs[i] == false`).
- `INV-2.3`: `ByAddress` captures are `Operand::Copy(p)` with `p.is_bare()`, and trailing `capture_home` slots match `ByAddress && is_homed(ty)` identically in `closure_env_type`, `prologue`, and `Rvalue::Closure` emission.
- `INV-2.4`: Any `ByAddress` capture omits `closure_copy_glue`.
- `INV-2.5`: Writes through `ByAddress` in a plain `FnOnce` update the caller's variable; moved `InPlace` `Ref` uses `bork_ref_move_out` (slot zeroed).
- `INV-2.6`: Public ABI and runtime unchanged (`CLOSURE_ENV_HEAD == 3`, `declare.rs` untouched).
- `INV-2.7`: `capture_kind` and `TyCtx::closure_capture_kind` removed (note: `src/typeck/tests/calls.rs:77` updated because calling a named `FnOnce` closure `d` captures `d` `InPlace`, while written siblings remain `ByAddress`).
- `INV-2.8`: Omitting `closure_copy_glue` does **not** waive `ref_register_drop` on `%env.field` (verified by IR test, debug-runtime `BORK_LEASE_AUDIT=1` test across 3 collector policies, and both IR + exec mutations).
- `INV-2.9`: Generic mixed closure verified post-monomorphization (`inv_2_9_generic_mixed_closure_monomorphized`).

## Tests executed (via `scripts/guarded.sh`)

- `tests/closure_captures.rs`: **16/16 ok** (includes `debug_runtime_lease_audit_mixed_fnonce_clean` with `BORK_LEASE_AUDIT=1` on default, `rc-hybrid`, and `tracing`, `outstanding == 0`).
- `cargo test --features codegen --lib closure`: **92/93 ok**, then updated `typeck::tests::calls::a_call_of_a_field_makes_the_closure_as_strong_as_the_field` for `INV-2.7` → `typeck::tests::calls`: **5/5 ok**.
- `tests/executable_gate.rs` (`closure`): **7/7 ok**.
- `tests/mir_golden.rs`: **1/1 ok**.
- `tests/call_targets.rs`: **3/3 ok**.
- `typeck::tests::closures::capture_work_scales_linearly_with_undo_stack`: **1/1 ok**.

## Mutations (7/7 caught)

| Mutation | Test | Result |
|---|---|---|
| Gate `cx.ref_register_drop` by `!has_by_address` (`INV-2.8`) | `inv_2_8_mixed_env_registers_ref_drop_without_copy_glue` (tightened to `%env.field`) + `debug_runtime_lease_audit_mixed_fnonce_clean` | CAUGHT (IR + exec) |
| Drop `any_assigned && !any_moved` (D1) | `pure_fnmut_keeps_read_only_sibling_by_address_d1` | CAUGHT |
| Force `InPlace` when `any_moved` (`#558`) | `issue_558_write_and_move_keeps_the_write` | CAUGHT |
| Ignore per-capture mode in `check_closure_borrows` | `check_closure_borrows_allows_read_only_ref_sibling_but_rejects_mutated` | CAUGHT |
| Drop `ByValue` write check in `mir/verify.rs` | `mir_verifier_rejects_mutated_closure_capture_invariants` | CAUGHT |
| Drop false `owned_refs` check in `mir/verify.rs` | `mir_verifier_rejects_mutated_closure_capture_invariants` | CAUGHT |
| Drop missing `owned_refs` drop check in `mir/verify.rs` | `mir_verifier_rejects_mutated_closure_capture_invariants` | CAUGHT |

## Scalability counters (`capture_work_scales_linearly_with_undo_stack`)

| Workload | Small | Medium | Large | Ratio |
|---|---|---|---|---|
| Control (no closures) | `visits=0, declared=0, alias=0, undo=0` | — | — | exact 0 |
| #1 Single closure, `N` captures (`hir_of`) | `100 → 202` | `1000 → 2002` | `10000 → 20002` | `9.991x` |
| #2 `N` independent closures | `100 → 200` | `1000 → 2000` | `10000 → 20000` | `10.000x` |
| #3 Deeply nested closures (`N = 50, 100, 200`) | `50 → 102` | `100 → 202` | `200 → 402` (undo `400`) | `1.990x` |
| #4 `N` sequential scopes (undo stack) | `100 → 300` (undo `200`) | `1000 → 3000` (undo `2000`) | `10000 → 30000` (undo `20000`) | `10.000x` |
| #5 Alias chain `a0..aN` | `100 → 200` (alias `100`) | `1000 → 2000` (alias `1000`) | `10000 → 20000` (alias `10000`) | `10.000x` |

## Corpus & `fnonce.py` differences

- **826 corpus programs** (shared `libbork_runtime.a`): `476 SAME_CODE`, `288 SAME_REFUSAL`, `62 DIFF_CODE`, `0 DIFF`.
  - All 62 `DIFF_CODE` programs contain `move` closures whose `move Fn` prologue now accesses the `InPlace` env slot directly instead of copying into a redundant stack `alloca`. `MIR diff` on `move_returned_adder.bork` is empty (0 bytes).
  - Executed all 62/62 binaries: **62/62 identical exit code and stdout, 0 mismatches**.
- **840 `fnonce.py` programs**: `0 LOST`, `0` new ways, `172` exact unchanged `KNOWN_555`, `36 promise REFUSED`, `152 many REFUSED`, `274 Fn/FnMut RIGHT`, `62 Fn/FnMut REFUSED`.
  - The 10 reported `FAIL | another result: 6, 56` rows are all `beside a write` cases where `f95a906` silently lost `w = w + 5` (`exit 6`) and `#558` preserves it (`exit 56`).

## Not executed (NOT marked PASS)

- Full `cargo test` suite (runs in CI per `AGENTS.md`).
- M3/M4-specific scalability workloads #6–#7 (`FnOnce` calls, `CallClosure` args).
- Exact `lease.rs` fixpoint iteration count diff against `f95a906` (workload #9).
- Separate `#559` baseline $O(L \cdot B)$ branch-join optimization (deliberately out of scope).
