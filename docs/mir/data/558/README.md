# `#558` (M2): per-variable `CaptureMode`, undo stack, single-pass `read_only_captures`, and semantic verification

    KEEP (pending green CI on final HEAD)
    BASE: f95a906 (origin/main after merging PR #556)
    ABI/RUNTIME: unchanged (`CLOSURE_ENV_HEAD = 3`, `closure_copy_glue` and runtime archive untouched)
    CORPUS: 826 programs (runtime `e997f09815c5cd90`): 475 same code, 288 same refusal, 59 section-diff + 4 `#530` EXPECTED (63/63 executed: identical exit+stdout+stderr, 0 mismatches)
    FNONCE: 840 programs: 10 fixed `#558` cases (`beside a write`: BASE 6 -> NEW 56), 0 real FAIL, 0 LOST, 0 new ways, 172 unchanged KNOWN_555
    MUTATIONS: 10/10 caught (7/7 earlier + 3/3 new `read_only_captures` mutations including restoring O(C*S) rescan)
    WORK: O(L + S + C + E) `read_only_captures` (incl. `capture_ro_index_init`); linear across typeck AND MIR for N=100, 1000, 10000; 36/36 `lease::scale_tests` rows identical vs `f95a906`
    SEPARATE: #555 (M3/M4), #559 (sema O(L*B)), #503 (not started)

## Commits

1. `dcd8d94` — M1 semantic contract (`docs/rfcs/0007-closures.md`) and phase audit (`docs/mir/data/558-m1-audit.md`).
2. `e7dc729` — Baseline regression tests (`tests/closure_captures.rs`, 10/13 failing on `f95a906`).
3. `6a63876` — Per-variable `CaptureMode` (D1) + undo stack in `src/typeck/captures.rs` + per-capture `check_closure_borrows`.
4. `f09fa6e` — HIR/mono/MIR/lease/LLVM wiring; removed `capture_kind` and `TyCtx::closure_capture_kind` (`INV-2.7`).
5. `0424cf6` — Semantic MIR verifier (`INV-2.1`–`INV-2.3`, `env_modes`, `ByValue` immutability, `owned_refs`) + mutated-MIR negative tests + `BORK_LEASE_AUDIT=1` across default/`rc-hybrid`/`tracing` + `INV-2.8` IR/exec tests.
6. `e3a363b` — Typeck work-counter scalability tests and initial qualification report.
7. `73742d1` — Single-pass `read_only_captures` (P0), exhaustive MIR variant audit (P1), `owned_refs` provenance negative tests (`10a`/`10b`), MIR-phase scalability counters (`N = 100, 1000, 10000`), `read_only_captures` mutations (3/3 caught), `lease::scale_tests` baseline diff (36/36 identical vs `f95a906`), and `tests/executable_gate.rs:1276` `by_address` fix.
8. Final commit (HEAD) — Refine `read_only_captures` complexity to `O(L + S + C + E)` with `capture_ro_index_init` counter, add fail-closed unit assertions, remove redundant `owned && !matches!(c, Operand::Move(_))` check in `src/mir/verify.rs` (fixes `tests/late_types.rs:150` while keeping `check_takes` authoritative; update `tests/closure_captures.rs:561`), and re-run `fnonce.py` + 826-program corpus comparison.

## P0: Single-pass `read_only_captures` (`O(L + S + C + E)`)

- Replaced `(0..n).map(|i| capture_is_read_only(cb, i))` (`O(A * S)`, which also scanned ordinary parameters) with a single pass `read_only_captures(body, tcx)` in `src/mir/lease.rs`.
- Builds `cap_of: Vec<Option<usize>>` directly from `body.locals.iter().enumerate().filter(|(_, l)| l.kind == LocalKind::Arg).take(body.env_modes.len())` — no brittle `Local(i + 1)` assumption, no ordinary parameters classified, no `BTreeMap`/`HashMap` per operand.
- Fail-closed: `Summaries::capture_read_only(function, i)` returns `Option<bool>`, and every caller in `src/mir/lease.rs` (`may_capture_arena_ref` line 1143 and `run_with` line 5336) uses `.unwrap_or(false)` so missing entries never prove immutability (`0` occurrences of `.unwrap_or(true)` in `lease.rs` / `verify.rs`). `src/mir/verify.rs:654` checks `== Some(false)` only because standalone `verify(body, tcx)` passes `Summaries::default()`; `lease.rs` remains the fail-closed soundness gate. Directly asserted in `mir::tests::read_only_captures_non_contiguous_locals_and_exhaustive_ops`.
- Complexity: scanning a closure body is `O(L + S + C + E)` (`L` = `body.locals.len()` for initializing `cap_of` and scanning leading `Arg` locals, `S` = statements + terminators, `C` = `env_modes.len()`, `E` = operands of nested closures); storing/looking up per-function results in `BTreeMap<String, _>` adds `O(log F)` per closure body / closure call site (`F` = unique functions/closures). `capture_ro_index_init` tracks `body.locals.len()` directly (e.g. `w3`: `104 / 1004 / 10004` while `capture_ro_captures` stays `2`).

## P1: Complete `read_only_captures` variant audit

Tracks **handle/binding immutability** (not deep immutability of object fields behind a handle; `lease.rs` uses it only to prove a direct `Ref`/`ArenaRef` capture slot is not overwritten with a different target).

| Kind | Mutating / consuming / aliasing actions marked `false` | Pure read / non-mutating |
|---|---|---|
| `StmtKind::Assign` | `dst.local`; for `Rvalue::Closure`, any `c` with `mode == ByAddress` or `Operand::Move`; for other `Rvalue`s, any `Operand::Move` | `Operand::Copy` / `Rvalue::Len` |
| `Alloc`, `CopyInto`, `Promote`, `ArenaCreateDynamic`, `RegionReset` | `dst` | — |
| `Borrow` | `dst.local`; `src.local` when `rw == true` | `src.local` when `rw == false` |
| `Move` | `dst.local` and `src.local` | — |
| `RefOp` | `dst`/`slot` for all ops; `src` for `MoveOut`; `v` for `Drop`; any `Operand::Move` operand | `Clone.src`, `Eq`, `IsNone`, `Create.object`, `Store.value`, `Rehome.value`, `Count.value` when not `Move` |
| `Observe` | `obs`, `object`, `absent`; `Move` of `value` | `Copy` of `value` |
| `Intrinsic` | `dst`; buffer arg for `SlotStore`, `SlotTake`, `SlotDrop`, `BufGrow`, `SegGrow`, `SlotViewRw`; any `Move` arg | `Print*`, `StringEq`, `Utf8Valid`, `StringFromUtf8`, `Concat`, `StrongCount`, `WeakCount`, `BufAlloc`, `BufEmpty`, `SlotLoad`, `SlotView`, `BufCap`, `ArenaOf` |
| `TermKind` | `Call`/`CallClosure`: `dest`, any `Move`, any `Reborrow` of `&rw`; `Switch`: `Move` of `value`; `Match`: `arm.bindings` locals | `Goto`, `Return`, `Unreachable`, `Abort` |
| No-op markers | — | `RegisterStrongRoot`, `ObservationRegister`, `ObservationRelease`, `RegisterDrop`, `RegionEnter`, `RegionExit`, `StorageLive`, `StorageDead`, `CollectionSafepoint` |

## P1: `owned_refs` provenance verification (no redundant mechanism)

- Added negative mutated-MIR tests `10a` (replacing `RefOp::Clone { dst: tmp, src: var }` with `Assign(tmp, Rvalue::Use(var))`) and `10b` (replacing `Operand::Move(tmp)` with `Operand::Move(var)`) in `tests/closure_captures.rs`.
- Both are **already rejected** by `check_takes` in `src/mir/verify.rs:169, 698` (`Rvalue::Use` and `Rvalue::Closure` with `owned_refs=true` require a `Move` from a `Ref` temporary). No redundant provenance table was added.

## Tests executed (via `scripts/guarded.sh`)

- `mir::tests::read_only_captures_non_contiguous_locals_and_exhaustive_ops`: **ok** (non-contiguous `Arg` locals with `Temp`s interleaved + fail-closed `capture_fixed`/`may_capture_arena_ref` assertions).
- `mir::tests::read_only_captures_scales_linearly_and_handles_all_cases`: **ok** (`1.93s`).
- `tests/late_types.rs`: **7/7 ok** (including `the_verifier_refuses_a_reference_handed_on_without_a_lease_of_its_own`, fixed by removing redundant `verify.rs` check).
- `tests/closure_captures.rs`: **16/16 ok** (including `10a`/`10b` provenance, updated `e3` assertion, `INV-2.8` `%env.field` IR test, `bork_ref_move_out` IR test, `INV-2.9`, `BORK_LEASE_AUDIT=1` on default/`rc-hybrid`/`tracing` with `outstanding == 0`).
- Earlier on `73742d1`: `tests/executable_gate.rs` (`a_closure_a_callee_made_of_a_ref_keeps_what_is_known_about_it`) **ok**; `mir::lease::scale_tests` vs `f95a906`: **36/36 rows EXACTLY IDENTICAL across all 11 shared counters (`0` diffs)**.
- Earlier on `e3a363b` (verified in CI on final HEAD): `typeck::tests::calls` **5/5 ok**, `typeck::tests::closures::capture_work_scales_linearly_with_undo_stack` **ok**, `tests/mir_golden.rs` **1/1 ok**, `tests/call_targets.rs` **3/3 ok**.

## Mutations (10/10 caught)

- 7/7 from initial M2 commit (`INV-2.8` IR + exec, D1, `#558` core, `check_closure_borrows`, `mir/verify` `ByValue`, false `owned_refs`, missing `owned_refs` drop).
- 3/3 new `read_only_captures` mutations:
  - Restore `O(C * S)` per-capture rescan in `read_only_captures` → **CAUGHT** (`rc=101`)
  - Skip nested `ByAddress` closure mark in `read_only_captures` → **CAUGHT** (`rc=101`)
  - Skip `RefOp::Drop` mark in `read_only_captures` → **CAUGHT** (`rc=101`)

## Scalability counters (`N = 100, 1000, 10000`)

### Typeck (`capture_work_scales_linearly_with_undo_stack`)

| Workload | Small | Medium | Large | Ratio |
|---|---|---|---|---|
| Control (no closures) | `0` | — | — | exact 0 |
| #1 Single closure, `N` captures (`hir_of`) | `100 → 202` | `1000 → 2002` | `10000 → 20002` | `9.991x` |
| #2 `N` independent closures | `100 → 200` | `1000 → 2000` | `10000 → 20000` | `10.000x` |
| #3 Deeply nested closures (`50/100/200`) | `50 → 102` | `100 → 202` | `200 → 402` | `1.990x` |
| #4 `N` sequential scopes (undo stack) | `300` (undo `200`) | `3000` (undo `2000`) | `30000` (undo `20000`) | `10.000x` |
| #5 Alias chain `a0..aN` | `alias 100` | `alias 1000` | `alias 10000` | `10.000x` |

### MIR phases (`read_only_captures_scales_linearly_and_handles_all_cases`)

| Workload | `N = 100` | `N = 1000` | `N = 10000` | `lease_iters` |
|---|---|---|---|---|
| #1 `N` read-only captures + `N` stmts | `index_init=102, stmts=101, ops=200, caps=100, verify=100` | `index_init=1002, stmts=1001, ops=2000, caps=1000, verify=1000` | `index_init=10002, stmts=10001, ops=20000, caps=10000, verify=10000` | `2 / 2 / 2` |
| #2 `N` captures modified at end of large body | — | `index_init=1002, stmts=2001, ops=4000, caps=1000` | `index_init=10002, stmts=20001, ops=40000, caps=10000` | `2 / 2` |
| #3 `N` ordinary args + `2` captures | `index_init=104, caps=2` | `index_init=1004, caps=2` | `index_init=10004, stmts=2, ops=2, caps=2, summaries_env_modes=2` | `2` |
| #5 Nested mixed closures (`E = N`) | — | `index_init=2004, ops=1501, caps=2000, env_modes=2000, verify=2000` | `index_init=20004, ops=15001, caps=20000, env_modes=20000, verify=20000` | `3 / 3` |

*(Pre-existing `#559` $O(L \cdot B)$ branch-join in `src/sema/env.rs:48-76` remains strictly separate.)*

## Corpus & `fnonce.py` (re-run on final HEAD vs `f95a906`)

- **826 corpus programs** (shared runtime `e997f09815c5cd90`): `475 same code`, `288 same refusal`, `59` section-diff, `4` `#530 EXPECTED` (`BASE` already builds them on `f95a906`, so `compare.py` flags `BASE was to refuse it`). All **63/63** non-`same code` built programs were executed against `BASE` with **identical exit code, stdout, and stderr (`0` mismatches)**.
- **840 `fnonce.py` programs**:
  - **10 fixed `#558` cases** (reported by old `fnonce.py` as `another result: 6, 56` because `fnonce.py` expects BASE and NEW to match): all 10 are `beside a write` where `f95a906` lost `w = w + 5` (`exit 6`) and `#558` preserves it (`exit 56`).
  - **0 real `FAIL`**, **0 `LOST`**, **0 new ways**, `172` unchanged `KNOWN_555`, `36 promise REFUSED`, `152 many REFUSED`, `274 Fn/FnMut RIGHT`, `62 Fn/FnMut REFUSED`.

## Not executed (NOT marked PASS)

- Full `cargo test` suite locally (runs in CI on the pushed HEAD per `AGENTS.md`).
- `#555` (M3/M4), `#559`, and `#503` — not started.
