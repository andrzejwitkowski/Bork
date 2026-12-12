# #443 Enable executable adaptive `Ref<T>` (level-C scenarios + language-level A5) Implementation Plan — REVISED

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable executable adaptive `Ref<T>` (`Capability::AdaptiveRef`) — publicly, and only as the final accepted change — after every level-C scenario in #443 executes against the Policy T collector activated by #438 and language-level A5 is recorded with actual runs (exit codes), never by assertion.

**Architecture:** #438 (merged, `origin/main` 6be6870) provides the entire runtime side: pending-event accounting (E1/E2/E3), `bork_gc_poll` at generated safepoints, `BORK_ADAPTIVE_GC=tracing` + `BORK_ADAPTIVE_GC_EAGER=1`, transactional `destroy_set`, `bork gc stats` with `backward_seen`, and the debug-ledger audit (`BORK_LEASE_AUDIT=1`). The missing half is the front half: `Mode::Plan` MIR build rejects any program mentioning `Ref<T>` (`check_no_adaptive_ref`, `src/mir/build/mod.rs`), conversions `ArenaToRef`/`RefToArena` lower only for the planner as `RefOp::Clone` (`src/mir/build/expr.rs:67-74`) — a lowering the executable verifier expressly forbids across types (`src/mir/verify.rs`: "only a `Rehome` converts") — and no corpus program creates a backward lease. Conversions therefore lower as `RefOp::Rehome` with `adaptive` taken from the **destination** type, reusing the runtime `rehome()` (`crates/bork_runtime/src/refs.rs:201`), which already handles `None`, expired-Weak→`None`, the temporary upgrade pin, and reclassification; `Create` is never applied to an expired Weak payload, and `same_ref_type` is not weakened to permit cross-type `Clone`. Activation is staged: all conversion/planner/verifier/corpus work lands and is validated on a restricted test-compilation path (or the enabling branch) behind the still-present public gate, and removing the public `Capability::AdaptiveRef` gate is the **last** merged change, after level-C and language-level A5 are recorded. The full executable verifier (`verify_executable_with` at codegen, `src/codegen/llvm/mod.rs:82`) stays enabled throughout.

**Tech Stack:** Rust compiler (`src/mir/build/{mod,expr,refs,place,own}.rs`, `src/mir/{verify,lease,plan,safepoint,body}.rs`, `src/codegen/llvm/{mod,lower,buf,context}.rs`, `src/frontend.rs`, `src/codegen_gate.rs`), runtime (`crates/bork_runtime/src/{refs.rs,arena.rs,arena/collector.rs,arena/gc_config.rs}`), Bork corpus (`programs/build/**`), test harnesses (`tests/programs.rs`, `tests/executable_gate.rs`, `tests/generated_safepoint.rs`, `tests/mir_build.rs`, `tests/adaptive_publication.rs`, `tests/safepoint_gate.rs`).

**Spec:** issue #443; parent #391; level-C parent #397; RFC 0008 §§3.3, 3.4, 3.5, 5.5 (T1), 5.6 (O1), 6.3 (adaptive ABI), 8.4 (SP), 11.3 C, 17.A5 (`docs/rfcs/0008-adaptive-references.md`); #438/PR #444 (collector activation, merged); #440 (executable-gate precision regressions, readiness input); #403 (mandatory Weak-across-backedge case); `AGENTS.md` (test throttling, review-thread rule).

## Global Constraints

- Branch from `origin/main` (6be6870 or newer) — **not** from `feat/418-p3-followup`. One PR per Part below, each green on its own; Parts 2–5 never land before the Part they depend on.
- **Activation boundary (P1):** the public `AdaptiveRef` gate is **not** removed in the first merged PR. Enabling work proceeds on a staged branch / restricted test-compilation path (Task 2 records which mechanism and why); public activation is the final accepted change (Part 5), after Tasks 7–13 are recorded. The full executable verifier runs on the restricted path exactly as in production — no verifier bypass anywhere in this plan.
- No public language collection API (RFC §3.6, D2). Language programs trigger collection only through generated safepoints (pending polls, `BORK_ADAPTIVE_GC_EAGER=1`); `bork_force_collect` stays harness-only (`cfg(test)`).
- Policy baseline is T + explicit `BORK_ADAPTIVE_GC=tracing`. Policy R/R-hybrid (#392), SmallArena (#393) and adaptive triggers (#394) are out of scope for enabling; nothing here may silently select another policy, and no new runtime ABI is introduced unless a demonstrated limitation requires it (record the demonstration first).
- `when` over `Ref` stays unsupported (`Capability::MatchRef` still rejects it in `src/mir/build/own.rs`); every scenario uses `if val`, as RFC §3.4 does. Enabling `Ref` does not smuggle in `when`-over-`Ref`.
- **Per-fixture expectations (P1), replacing any universal gate assertion:** every adaptive fixture carries an explicit expected outcome per configuration (Task 11's matrix): the runtime `RefKind` actually produced (Strong/Back/Weak/Arena/Borrow/`None`), whether the backward gate opens (`backward_seen`), whether collection/reclamation must have happened, and the lease-audit counters that must hold. A valid adaptive reference can be Strong, Arena, Borrow or `None` **without** opening the gate; such fixtures assert that honestly. `backward_seen=1` / `adaptive_backward_leases>0` are asserted **only** for fixtures whose expected outcome is a genuine Back lease, and no fixture may introduce an unrelated backward lease merely to satisfy the harness.
- A scenario is "passed" only with a recorded run per configuration: build exit code, run exit code, stdout, and the relevant `bork gc stats` / `BORK_LEASE_AUDIT` line. A box in #443 is ticked by linking that record, not by the program existing.
- Every precision rewrite forced by #440 is recorded in #443 with its case number (1–5) and keeps the same observable outcome; weakening a scenario to make it pass is forbidden — if the observable must change, that is a #440 fix, not a rewrite.
- Test runs follow `AGENTS.md`: `export LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu`, `nice -n 19 cargo test -j1 --features codegen -- --test-threads=1`, background to a log file, narrow targets first; `clang` on `PATH`; whole `--lib` before pushing; golden targets re-run after any prelude/comment change (spans move).
- Mutations used as evidence (Tasks 5, 10, 11) are reverted before the commit that cites them; the PR body records which mutation made which test fail, per #444.

## Review Focus

- **Conversion via `Rehome` (P1):** `ArenaToRef`/`RefToArena` lower to `RefOp::Rehome { dst, owner, value, adaptive }` with `adaptive = tcx.is_adap_ref(destination_type)` (mirroring `materialize` in `src/mir/build/place.rs:188` and `ref_create`'s `adaptive` selection in `src/mir/build/refs.rs`). The runtime `rehome()` already: returns `None` for a `None` source without touching arenas; upgrades a live Weak under a temporary pin (`weak_upgrade_internal` + `TempPin` ledger acquire/release) and returns `None` for an expired Weak; then `create_ref(.., adaptive)` reclassifies (Back if adaptive and backward, Strong forward, Weak otherwise). `Create` is never used on an (expired) Weak payload — `create_ref` asserts live source/target arenas and would misclassify. `same_ref_type` checks in `src/codegen/llvm/lower.rs` (`Clone`/`MoveOut` same-type) are **not** weakened; cross-type handling lives only in `Rehome`, exactly as `src/mir/verify.rs` requires.
- **Conversion ownership contract (specified in Task 2, pinned in Task 3):** `Rehome` does **not** consume its source (`src/mir/body.rs`: `Rehome` walks its value as `Use::Op`, unlike `MoveOut`'s `Use::Consume`). Therefore: (a) the source temporary/local keeps its own lease and its own exactly-once cleanup (drop of the source slot releases the source handle; the rehomed handle is an independent lease owned by `owner`); (b) the destination's owner is the `ArenaTarget` the destination slot belongs to — for a bare temporary produced by a conversion expression, the current sink (`self.sink`, as `ref_create` uses for its `source`), resolved again at the consuming store/return by `materialize`/`materialize_returned_local`; (c) provenance: the planner/verifier treat `Rehome`'s value origins as the converted value's origins (`origins()`/`confine(owner, &v)`, `src/mir/plan.rs:877`; lease `conf(.., !adaptive, ..)` + carrier `owners(owner)`, `src/mir/lease.rs:2590`) — **not** `clone_origins`/`local_lease`, which are `Clone`-only (`src/mir/plan.rs:867`).
- **Planner/executable consistency (P1):** planner mode (`Mode::Planner`, `build_program_for_planner`) and the executable path must agree on conversion semantics, or placement (P1′ `AdaptivePublication`, P3 confinement) and the trusted `RetOrigin` contract diverge silently. Today the planner sees conversions as `Clone` (`clone_origins` + `local_lease` + `promote_unknown`'s `RefOp::Clone` unresolved-read handling, `src/mir/plan.rs:1155`). Task 4 audits both paths together and lands source+MIR regressions: converted reference **returned** from a function, converted reference **derived from a field**, and converted reference through a **generic instance** — placement must be identical in planner and executable modes for these, and `promote_unknown` must treat a `Rehome` read the way it treats a `Clone` read (or Task 2 records why the existing rules already cover it, with the regression proving it).
- **Static obligations are not runtime-checkable in release:** T1 windows around a safepoint and the O1 observation lifecycle must be enforced by the verifier (`src/mir/lease.rs`, `src/mir/safepoint.rs::verify_executable_with` at codegen) on the new programs, on the restricted path included. Pinned in Task 12; a scenario that builds only because a check skips adaptive bodies (`AdaptiveTaint` today skips `Mode::Lifetimes` functions touching `Ref`, `src/mir/build/mod.rs:128`; `src/frontend.rs` then silently downgrades those to no diagnostics) is a soundness bug, not a pass. Task 6 audits every such skip.
- **TE+ completeness for adaptive containers:** `Vec`/`Buf`/`SegVec` elements, enum payloads and closure captures of type `Ref<T>` must retain/release exactly once across grow, promote, overwrite and arena death. `BufGrow`'s memcpy-then-zero-source + `bork_debug_lease_relocate` is the valid T1 transfer protocol (`src/codegen/llvm/buf.rs:168-179`), **not** a bug to fix; mutations target its individual obligations (Task 10).
- **Weak-across-backedge timing (P1):** the resurrection fixture must prove, not assert, safepoint placement: upgrade **before** a real collecting safepoint (loop backedge under EAGER denotable in MIR/IR and counted in `bork gc stats`), the pin survives that collection (`collections>0` while the cycle stays alive), and only after the pin is released is the cycle reclaimed with expired-Weak outcomes. EAGER cannot resurrect an already-collected arena; no fixture claims otherwise.
- **Gate precision (#440) vs. scenario validity:** a level-C program rejected with `internal error: invalid MIR` by one of the five known precision cases is triaged in Task 13, not silently dropped or rewritten into a weaker claim.

---

## Part 0 (spike PR or first commit of Part 1): baseline and the load-bearing facts

### Task 1: Record the pre-enabling baseline on `origin/main`

**Files:** none changed; findings go in the PR body of Part 1 and a `## Baseline (recorded)` section appended to this plan.

- [ ] **Step 1:** Confirm the gate as merged: `bork build` of `programs/build_fail/adaptive_refs/not_lowered.bork` exits non-zero with the `adaptive-ref` diagnostic; `programs/check/adaptive_refs/conversions.bork` type-checks but does not build; `tests/adaptive_publication.rs::executable_path_still_rejects_adaptive_ref` passes.
- [ ] **Step 2:** Run the #438 matrix targets and record the honest scope line: `programs_corpus_build_tracing_eager` / `programs_corpus_equivalence_between_off_and_tracing_eager` green with `backward_seen=0` asserted for every legacy corpus program (no program opens the gate, so no collection runs).
- [ ] **Step 3: Commit** (with Task 2) `docs: #443 baseline and enabling spikes`.

### Task 2: Spike — conversion contract, planner divergence, restricted path (decides Tasks 4 and 7)

**Files:** none changed (throwaway probes under the scratch dir); answers recorded in this plan before any gate flip.

- [ ] **Step 1 (Rehome contract fact):** Confirm against code (not assumption): runtime `rehome()` outcomes for `None` / live Weak / expired Weak / Strong / Back sources, for both `adaptive=false` and `adaptive=true` (`crates/bork_runtime/src/refs.rs:201-221`, `create_ref` classification at :48-73); `RefOp::Rehome` walk semantics (`Use::Op`, non-consuming) in `src/mir/body.rs`; verifier rules in `src/mir/verify.rs` (`Rehome`→temp-only dst, `adaptive` must match slot type, only-`Rehome`-converts). Record the resulting ownership contract (Review Focus, bullet 2) verbatim, including who owns the destination lease when the conversion result is: a bare temporary, an assignment to a local, a field/enum/container store, a call argument, and a return value.
- [ ] **Step 2 (planner divergence fact):** For the conversion shapes of Task 3 (returned conversion, field-derived conversion, generic-instance conversion), dump planner-mode and (probe) executable-mode MIR/placement and record every divergence: `Clone`'s `clone_origins`/`local_lease` vs `Rehome`'s `origins`/`confine`; `promote_unknown`'s unresolved-`Clone`-read seeding (does an unresolved `Rehome` read seed identically?); `RetOrigin` for a function returning a conversion. **Task 4 must close each recorded divergence** — the plan does not pre-decide whether that means the planner learns `Rehome` conversion (likely) or executable keeps a distinct op; it decides that the two modes agree, proven by the Task 3 regressions.
- [ ] **Step 3 (restricted-path fact):** Inventory how a restricted test-compilation path can exist without removing the public gate: candidates are (a) `Mode::Planner` bodies driven through the real codegen gate in tests (the `planner_ir` helpers in `src/codegen/llvm/mod.rs:202` already lower planner MIR and assert `_adaptive` symbols), (b) a new `#[doc(hidden)]`/test-only build entry mirroring `build_program_for_planner`, (c) keeping all enabling work unmerged on the staged branch until Part 5. Record the constraints each candidate imposes on Tasks 7–12 (corpus programs under `programs/build/**` are built by the *public* harness, so the decision must say exactly how level-C programs run before activation — e.g. fixtures executed via the test harness's restricted build, moved to the public corpus only at activation). Pick one, record why, delete the others from consideration.
- [ ] **Step 4:** Write the three answers into this plan. Do not flip anything on an assumption.

---

## Part 1 (PR 1): conversions and planner parity, public gate intact

### Task 3: Failing conversion-contract tests (before any lowering change)

**Files:**
- Modify: `tests/adaptive_publication.rs` (positive-form tests; `executable_path_still_rejects_adaptive_ref` stays until Part 5), planner/executable parity regressions alongside the existing `p1_*` tests.
- Test: `tests/adaptive_publication.rs`, `src/mir/plan.rs` unit tests, `src/mir/lease.rs` unit tests, `src/codegen/llvm/mod.rs` adaptive-symbol tests (twin assertions: the `ArenaRef` twin must not call `_adaptive` entrypoints).

**Interfaces — the pinned expectation matrix.** For each source kind × each destination kind, assert the runtime `RefKind` of the result, liveness extension/shortening, and exactly-once release of both source and destination handles:
- Sources: `None`; live Weak (target alive, backward); **expired** Weak (target arena dead); Strong (forward counted); Back (adaptive counted); structural references (read from a class field, an enum payload, a `Vec`/`Buf` element, a closure capture).
- Destinations: assignment to a `Ref<T>` local; store into a `Ref<T>` field; `push`/index-store into a `Ref<T>` container; argument to a function expecting `Ref<T>`; **returned** `Ref<T>` from a function (planner `RetOrigin` + executable placement must agree); generic conversion (`id<T>`, and a generic function converting its parameter, instantiated at each mono instance).
- Expected semantics per RFC §3.3: `ArenaRef→Ref`: `None`→`None`, expired Weak→`None`, live Weak→upgrade-pin→counted (Back if backward), Strong→counted reclassification; `Ref→ArenaRef`: result classified plainly (may be Weak; may shorten life). I12: a non-empty `Ref` never expires.

- [ ] **Step 1:** Write the matrix as executable-path tests (restricted path per Task 2 Step 3) + planner-parity tests (identical placement verdicts). **Step 2:** Run throttled; expect FAIL (planner-only `Clone` lowering and/or divergence). **Step 3: Commit** `test: conversion contract matrix for adaptive Ref (#443)`.

### Task 4: Lower conversions as `Rehome`; align planner and executable semantics

**Files:**
- Modify: `src/mir/build/expr.rs:67-74` (replace the planner-only `RefOp::Clone` arm with `RefOp::Rehome { dst: temp(e.ty), owner: <destination owner per Task 2 Step 1>, value: src, adaptive: tcx.is_adap_ref(e.ty) }`, available in `Mode::Plan` on the restricted path and in `Mode::Planner`; the non-planner arm stays the public-gate rejection until Part 5), `src/mir/build/mod.rs:85-89` (doc comment update: conversions are `Rehome`, not `Clone`), `src/mir/plan.rs` (audit `ref_op` for `Rehome`/`Clone`, `clone_origins`, and `promote_unknown`'s `RefOp::Clone` read rule — extend to `Rehome` reads if Task 2 found a divergence), `src/mir/lease.rs` (confirm `Rehome` Conf/carrier handling covers cross-type results; fix only if Task 3 proves a gap).
- Test: Task 3's matrix; `tests/adaptive_publication.rs` (all `p1_*` verdicts unchanged except where a recorded divergence is fixed); `src/codegen/llvm/mod.rs` adaptive-symbol tests extended to conversions (destination-adaptive ⇒ `bork_ref_rehome_adaptive*`, destination-plain ⇒ `bork_ref_rehome*`, and never `bork_ref_clone*` across types).

**Explicitly not done:** no `Create` on Weak payloads; no weakening of `same_ref_type` in `src/codegen/llvm/lower.rs`; no new `RefOp`; no new runtime ABI. If the Task 3 matrix proves `Rehome`+existing ABI insufficient for some cell, stop and record the demonstrated limitation — ABI changes need their own justification and are not smuggled into this PR.

- [ ] **Step 1:** Implement the `Rehome` lowering + planner alignment. **Step 2:** Run Task 3's matrix; expect PASS, including expired-Weak→`None` (not a dangling counted lease) and returned/field-derived/generic parity. **Step 3:** Run `cargo test --features codegen --test adaptive_publication --lib mir::plan mir::lease`; expect PASS with no placement change outside recorded divergences (each changed golden row classified in the commit message, #418-style). **Step 4: Commit** `feat: lower ArenaRef<->Ref conversions as Rehome, planner parity (#443)`.

### Task 5: Pin the verifier on the real codegen path (P2)

**Files:**
- Modify: `tests/executable_gate.rs` (unit-level `verify_executable_with` fixtures, kept) **plus** an integration test that drives actual LLVM emission: a valid adaptive program builds to an executable; an invalid twin (scoped publication into a `Ref` slot; double observation release via MIR edit where expressible) is rejected by `bork build` with `internal error: invalid MIR`, not merely by a direct verifier call. Reuse the corpus/`bork build` harness in `tests/programs.rs` or the `src/codegen/llvm/mod.rs` IR helpers — pick the one that exercises `verify_executable_with` at `src/codegen/llvm/mod.rs:82`.

- [ ] **Step 1:** Add the clean/rejected **emission** fixtures. **Step 2:** Run; expect PASS. **Step 3 (mutation, reverted — must hit the real path):** temporarily skip adaptive bodies in the codegen gate (`src/codegen/llvm/mod.rs`); the emission-level rejected fixture must now **build** (test fails), proving the integration test covers production gating, not just the `executable_gate.rs` helper. Restore; re-run green. **Step 4: Commit** `test: executable gate pinned at LLVM emission for adaptive Ref (#443)`.

### Task 6: Audit every adaptive skip in frontend lifetime checks (P2)

**Files:**
- Modify (audit first, code second): `src/mir/build/mod.rs` (`AdaptiveTaint` + `Mode::Lifetimes` rejection path), `src/frontend.rs` (`ref_expiry_warnings`, `object_lifetimes` — both build `Mode::Lifetimes` bodies and silently return no diagnostics when the build fails), `src/mir/{ref_expiry,borrows,escape}.rs` (confirm each analysis is sound on bodies containing `Ref` conversions/`Rehome`; record per-analysis verdict), `src/codegen_gate.rs` (confirm `gate`/`describe` surface the right diagnostic once the restricted path exists — no silent swallow).

- [ ] **Step 1:** For each analysis, run it over the Task 7–10 fixture shapes (on the restricted path) and record: covered / skipped-by-taint / covered-but-unsound (with a failing probe). **Step 2:** Remove or narrow each skip the audit condemns: goal state is that `bork check` reports escape/borrow/expiry diagnostics for adaptive functions exactly as for `ArenaRef` twins. `MatchRef` remains the only adaptive-related rejection (`when` over `Ref`); every other `Capability::AdaptiveRef` rejection reachable from `check` paths is listed and justified or removed. **Step 3:** Add regression fixtures: an escape violation and an expiry violation written with `Ref` types produce the same diagnostics as their `ArenaRef` twins. **Step 4:** Run whole `--lib` (per `AGENTS.md`); expect PASS, no diagnostic-count change for legacy corpus programs. **Step 5: Commit** `fix: frontend lifetime checks cover adaptive Ref bodies (#443)`.

---

## Part 2 (PR 2, on the restricted path): level-C corpus — one program per scenario, paired controls, per-fixture expectations

### Task 7: Harness wiring and the expectation table

**Files:**
- Create: fixture directory for adaptive programs (name/location per Task 2 Step 3's restricted-path decision; if the decision keeps fixtures out of the public corpus until activation, they live under the test harness's restricted root and move to `programs/build/adaptive_refs/` in Part 5 — the move is mechanical and recorded).
- Modify: `tests/programs.rs` (per-fixture expectation table: stem → expected `RefKind` outcome, expected `backward_seen`, expected collection activity, expected audit counters, per configuration). Extend the `LEASE_BEARING` pattern; do not add a universal gate assertion.

- [ ] **Step 1:** Add the table with one trivial fixture per outcome class: `None` conversion (no gate), Strong forward `Ref` (no gate), Back lease (gate opens), Borrow/Arena structural read (no gate) — each asserting its own line, none borrowing another's. **Step 2:** Confirm the harness fails loudly when a fixture's observed `backward_seen`/audit counters differ from its row (temporarily flip one row; watch it fail; restore). **Step 3: Commit** `test: adaptive fixture harness with per-fixture expectations (#443)`.

### Task 8: §3.4 examples and conversions at language level

**Files:** Create fixtures (directory per Task 7):
- `s34a_holder_keeps_parent.bork` — RFC §3.4(a) verbatim shape; expected `1`. Outcome class: **Back** (`backward_seen=1`, `adaptive_backward_leases>0`).
- `s34b_unrooted_cycle.bork` — §3.4(b) cycle with no root; program itself defines no success output beyond termination. Outcome class: Back created, unrooted at scope exit.
- `s34b_unrooted_cycle_collected.bork` — collected twin: only `Weak` probes (`ArenaRef` fields read as Weak) held across a loop-backedge safepoint under EAGER; probes observe `None` for both cycle members after the collecting backedge. Outcome class: Back + collections>0.
- `s34c_plain_no_adoption.bork` — §3.4(c) control: identical shape with `ArenaRef` parent; expected `0`. Outcome class: **no gate** (`backward_seen=0`, `adaptive_backward_leases=0`) — the genuine no-gate control paired with (a).
- `conversions.bork` — §3.4(d) + §3.3 rows beyond Task 3: expired-Weak→`Ref` is `None` (no gate); Strong→`Ref` extends life (Back if backward); `Ref→ArenaRef` shortening (readable while rooted, `None` after the counted path goes); generic conversion. Each phase's expected class recorded in the table; where one program mixes classes, split it — one fixture, one expectation row.

- [ ] **Step 1:** Write the fixtures with header comments stating the expected outcome class per phase. **Step 2:** Run the Task 11 matrix (Off / Tracing / Tracing+EAGER × release/debug); expect (a)=1, (c)=0 in **every** configuration (RFC §3.5.6: before the gate opens or without Back leases, behaviour is exactly pre-RFC), and recorded stats matching each row. If (a) returns 0 or (c) returns 1, stop: classification is wrong, fix in Part 1's scope, do not adjust expectations. **Step 3: Commit** `test: RFC 3.4 examples and 3.3 conversions as built programs (#443)`.

### Task 9: Rooted cycle A–B–C, Weak timing proven, guard upgrade

**Files:** Create fixtures:
- `rooted_cycle_abc.bork` — `A -Back-> B -Strong-> C -Strong-> A`, rooted only at C through an outer-held handle: while held, observing through C reaches A and B (assert ids) in every configuration; after the outer handle is dropped and a collecting backedge passes (EAGER), `Weak` probes to all three give `None`.
- `weak_resurrected_then_released.bork` — the timing proof, three phases in one program with the safepoint made observable: (1) build an unrooted cycle, hold only a `Weak`; (2) upgrade the Weak (`if val`) **before** the collecting backedge — assert success, then cross a backedge that verifiably collects (`collections` increments in stats; the loop body must not rebuild the cycle); the cycle must still observe live afterwards (pin protects across a real collection); (3) release the pin, cross another collecting backedge, assert `None` + `IsNone` + expired-`Eq`. The MIR/IR placement fact (upgrade strictly before the backedge safepoint, release strictly before the second) is pinned by a `generated_safepoint`-style count assertion in Task 11, not by comment.
- `weak_behind_loop_backedge.bork` (#403 mandatory) — no upgrade: `Weak` lives across backedges that collect the cycle; after the loop `if val` gives `None`, `IsNone` true, expired-`Eq` true, no use-after-free (debug runtime silent). This is the never-resurrected twin of the previous fixture; the pair proves §3.5.3/§3.5.5 timing from both sides.
- `weak_upgrade_in_guard.bork` — upgrade attempted in a loop guard under EAGER (collection at the backedge, upgrade at the guard): rooted target always succeeds; unrooted target fails after the first collecting backedge; no abort in either runtime. **Recorded interpretation:** literal "upgrade during a collection" is not expressible in the language (collection runs inside the poll at safepoints, where no guard executes); this fixture is the closest language-level observation and the PR body must say so. It must not claim EAGER resurrects an already-collected arena — by construction the guard upgrade happens before the collecting backedge or after reclamation, never during.

- [ ] **Step 1:** Write the four fixtures. **Step 2:** Run the Task 11 matrix; expect §3.5.6 equivalence (Off vs Tracing vs Tracing+EAGER identical stdout/exit) everywhere except the Weak-outcome observables that are the assertion (resurrected-then-released vs behind-backedge differ by construction — stated in headers). **Step 3:** Run `BORK_LEASE_AUDIT=1` per configuration: ledger-consistent everywhere (`ledger_mismatch=0`, `unmatched_release=0`); under Off, a deliberately retained unrooted cycle is **not** required to reach `outstanding=0` (no collector runs — assert ledger consistency + the fixture's exact reclamation obligation only where the configuration collects). **Step 4: Commit** `test: rooted cycle, proven Weak timing, guard upgrade (#443, #397)`.

### Task 10: Containers, enums, closures, generics, scoped publication, O1

**Files:** Create fixtures:
- `vec_holds_ref_cycle.bork` — `Vec<Ref<Node>>` in a rooted outer arena is the only counted path to a cycle; grow (`push` past first capacity) + overwrite (`v[i] =`) exercised; live while held, `None` after clear + collecting safepoint. Outcome class: Back.
- `buf_holds_ref_cycle.bork` — same through the prelude `Buf` surface (`programs/build/buf/stack_ref_elems_release.bork` pattern): push, `bufGrow`, overwrite slot, buffer-arena death; each target released exactly once.
- `segvec_holds_ref_cycle.bork` — same through `SegVec<Ref<Node>>` (no element copies on growth): cycle reachable only through a segment element.
- `enum_payload_ref_cycle.bork` — enum variant carrying `Ref` is the only counted path; copy/move of the enum keeps the cycle alive exactly once (reference: `enum.copy` lowering tests in `src/codegen/llvm/mod.rs`).
- `closure_captures_ref_cycle.bork` — closure capturing a `Ref` closes a cycle; live while the environment is held, `None` after the closure is dropped + collecting safepoint.
- `generic_ref_field.bork` — generic class/function instantiated with `Ref<T>` after monomorphization forms and releases a cycle (mono instance is the executable shape; no purely-generic runtime claim).
- `scoped_publication_attempt.bork` **or** a `check_fail` fixture — attempt to publish a scoped value into a `Ref` slot. **Spike first (record the verdict):** pin whichever the compiler actually does (confined-placement promotion to `Program` by P1′ vs escape diagnostic), with the rule cited. Do not design a new error for this issue.
- `double_observation_cleanup.bork` — nested `if val` observations of one `Ref` (inner-first exit; twin phase outer-first via re-observation) + two live observations released in both orders. Audit: ledger-consistent, no invariant abort on the debug runtime (§5.6 hazard).
- Genuine no-gate adaptive controls (per-fixture rows, `backward_seen=0` expected): adaptive `Ref` that is `None`; forward-Strong `Ref` (holder older than target); `Ref→ArenaRef` plain-Weak read that expires without any Back lease ever existing.

- [ ] **Step 1:** Spike the scoped-publication verdict (one probe, `check` + restricted build); record it. **Step 2:** Write the fixtures at the recorded verdicts. **Step 3:** Run the Task 11 matrix; expect per-row outcomes, `backward_seen` matching each row (1 only for Back rows), audit ledger-consistent throughout. **Step 4 (mutations, reverted — the valid-protocol obligations, P2):** separately sabotage (i) missing source zeroing after `BufGrow` memcpy, (ii) missing `bork_debug_lease_relocate` call, (iii) missing trace registration for the grown buffer's `Ref` elements, (iv) wrong `adaptive` flag on the `SlotStore`/`Rehome` path for `Ref` elements, (v) missing overwrite cleanup in `store_take` for adaptive elements. Each sabotage must make at least one fixture above fail (double-release, audit mismatch, leaked counted lease, or `None`-vs-live flip); record which kills which, restore all. **Step 5: Commit** `test: containers/enums/closures/generics Ref cycles, scoped publication, O1 (#443)`.

---

## Part 3 (PR 3, restricted path): configuration matrix and language-level A5 evidence

### Task 11: Off / Tracing / Tracing+EAGER × release/debug, with per-fixture expected outcomes

**Files:**
- Modify: `tests/programs.rs` — the equivalence harness gains the RFC §3.5 matrix: **Off** (no env), **Tracing** (`BORK_ADAPTIVE_GC=tracing`, pending-driven polls only), **Tracing+EAGER** (`+ BORK_ADAPTIVE_GC_EAGER=1`), each on release and debug runtimes, for every adaptive fixture, compared against its Task 7 row. Legacy corpus (`programs/build/**` outside the adaptive fixtures) keeps **strict equivalence**: identical exit/stdout in all configurations and zero collector activity (`backward_seen=0`, polls/collections/destroyed = 0) — unchanged from #438.
- Modify (only if needed): `tests/generated_safepoint.rs` — an adaptive variant opening the gate through a language `Ref` (not the runtime-ABI harness) asserting exact EAGER poll counts, including the backedge/latch counts Task 9's timing proof relies on; existing ABI harness untouched.

**Expected-outcome rules (RFC §3.5, recorded in the harness):** before any backward lease exists, and for fixtures that never create one, all configurations are indistinguishable (§3.5.6). Where a Back lease exists: reachable objects are never destroyed (§3.5.1); unreachable-cycle reclamation timing may differ (Off: never; Tracing: at pending polls; EAGER: at every safepoint) and with it Weak-upgrade results, `IsNone`, `Eq`, and diagnostic counts (§3.5.5) — those cells assert the configuration-specific outcome from the fixture's row, never blanket equality. `outstanding=0` is required only where the configuration collects **and** the fixture's row says the cycle must be reclaimed; under Off a retained cycle asserts ledger consistency only.

- [ ] **Step 1:** Run the full matrix. Expect: legacy corpus strictly equivalent + zero activity; adaptive fixtures matching their rows cell-by-cell. Any legacy program reporting `backward_seen=1` means a prelude/internal path started creating backward leases — stop and investigate; do not widen the assertion. **Step 2 (mutation, reverted):** erase the latch poll in the adaptive generated-safepoint variant; the exact EAGER count must drop by the latch count (mirroring #438's 8→5 check) — this is also the safepoint-placement evidence for Task 9. Record and restore. **Step 3:** Run `programs_corpus_lease_audit_tracing_eager` restricted to the adaptive fixtures; expect complete reports matching each row. **Step 4: Commit** `test: RFC 3.5 configuration matrix for adaptive fixtures (#443)`.

### Task 12: Static-verifier evidence (T1 windows, O1 lifecycle) on the new programs

**Files:**
- Modify: `tests/executable_gate.rs` — clean fixtures: one adaptive program exercising a buffer relocation adjacent to a safepoint (T1 window), one exercising nested observations (O1). Rejected fixtures: MIR-edited twins (`findings_with`) that move a `Ref` write across a `CollectionSafepoint` (T1) and that add a second explicit observation release (O1), reusing the existing `move_twice`/`deref_named` edit helpers' pattern.
- No verifier changes expected; if a fixture shows the verifier *accepts* an invalid adaptive body, that is a Part 1 fix in the same PR, with the fixture flipped to `assert_rejected` first (red), then fixed (green), and the Task 5 emission test updated to cover the same shape.

- [ ] **Step 1:** Write clean + rejected pairs. **Step 2:** Run `--test executable_gate`; expect clean accepted, twins rejected with the named finding (T1/O1 text asserted, not just non-empty). **Step 3:** Confirm no existing negative fixture changed verdict (full `executable_gate` + `lease` unit tests green). **Step 4: Commit** `test: T1/O1 static obligations on adaptive programs (#443)`.

---

## Part 4 (PR 4, may merge with Part 3 if empty): #440 readiness triage

### Task 13: Classify every #440 trip, fix or rewrite — recorded in #443

**Files:**
- Modify: affected fixtures from Part 2 (rewrites only), `tests/executable_gate.rs` (fixtures flipping `assert_rejected → assert_clean` only for cases actually fixed here), and a `## #440 readiness (recorded)` section in this plan + a comment on #443.

- [ ] **Step 1:** For each Part 2 fixture, build on the restricted path (clean `origin/main` + Parts 1–3) and record the verdict per fixture: builds / rejected-by-#440-case-N (name the finding). **Step 2:** For each rejection choose, per #443's wording: (a) fix the precision case here (cases 1–5 in #440; own commit per case, `executable_gate` fixture flipped, no other negative verdict changes, #439 mutation checks still fail when sabotaged), or (b) rewrite the fixture keeping the same observable (same exit/stdout/`None` outcomes **and** the same expectation row) and record `fixture X rewritten around #440 case N; observable unchanged because …`. **Step 3:** Any rejection that is neither fixed nor rewritable without changing the observable stays **unticked in #443** with the case named — the issue's acceptance bar is not lowered to fit the schedule, and such a fixture blocks Part 5 activation. **Step 4: Commit** per case/fix as `fix: executable-gate precision case N (#440, #443)` or docs-only `docs: #440 readiness triage for #443`.

---

## Part 5 (PR 5): public activation — the final accepted change

### Task 14: Remove the public gate, move fixtures to the public corpus, record acceptance

**Files:**
- Modify: `src/mir/build/mod.rs` (delete the `Mode::Plan` `check_no_adaptive_ref` rejection and the non-planner conversion rejection in `src/mir/build/expr.rs`; `Capability::AdaptiveRef` end state per the recorded decision — recommended: keep the variant/`id()` if any rejection site remains, else remove it with its `ALL` entry and update `message()`; either way record the choice), `src/mir/capability.rs` (final sweep), `programs/build_fail/adaptive_refs/not_lowered.bork` (leaves build-fail in the same commit structure as Part 1's restricted-path tests — never half-moved; its `tests/mir_build.rs` entry updated atomically), fixture directory move to `programs/build/adaptive_refs/` if Task 2 Step 3 staged them elsewhere, `docs/rfcs/0008-adaptive-references.md` (§17 A5 row → language-level result with harness names; §11.3 C note), any `docs/references.md` `Ref` section still saying "front end only".
- No GitHub writes from the agent without the owner's go-ahead (Task 11 of the #285 plan is the precedent): prepare the #443 comment text (per-fixture × per-configuration: build/run exit codes, stats/audit lines, #440 rewrites) and post/tick only after approval.

- [ ] **Step 1:** Remove the public gate; flip `executable_path_still_rejects_adaptive_ref` to its positive form; confirm `bork build` of every adaptive fixture succeeds through the **public** path and `bork build` of `not_lowered.bork`'s former shape behaves per its new location's expectation. **Step 2:** Full validation, throttled and logged per `AGENTS.md`: whole `--lib`, `--test programs` (plain, `-g`, Off/Tracing/Tracing+EAGER, lease audit both runtimes, legacy strict equivalence re-asserted), `executable_gate`, `generated_safepoint`, `adaptive_publication`, `mir_build`, `safepoint_gate`, golden targets. Record actual exit codes per target (the #444 table format). **Step 3:** Update RFC + this plan's status section (done / not done / known limits, honestly — including the Task 9 guard-upgrade interpretation and any unticked #440-blocked box; if any box is unticked, activation does not merge). **Step 4:** Check CI against the PR's current head SHA; answer every review thread per `AGENTS.md` (fixed SHA / rebuttal with code / tracked-in issue) after each push. **Step 5: Commit** `feat: enable executable adaptive Ref (#443)`.

## Verification (final, all throttled per `AGENTS.md`)

```bash
export LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu
nice -n 19 cargo test -j1 --features codegen --lib > /tmp/bork-443-lib.log 2>&1            # expect exit 0
nice -n 19 cargo test -j1 --features codegen --test programs --test executable_gate \
  --test generated_safepoint --test adaptive_publication --test mir_build --test safepoint_gate \
  -- --test-threads=1 > /tmp/bork-443-tests.log 2>&1                                          # expect exit 0
# runtime, both flavours (in crates/bork_runtime): dev, dev+debug-runtime, release, release+debug-runtime
```

Every number in the PR body (passed counts, exact poll counts, stats/audit lines) comes from these logs, not from memory.

## Risks, tradeoffs, and open questions

- **Conversion is `Rehome`, full stop.** The remaining unknowns are narrower than the first draft feared: the destination-owner `ArenaTarget` for each conversion context (Task 2 Step 1 records it per context), and whether `promote_unknown` needs a `Rehome` read rule (Task 2 Step 2). Both are facts to record, not designs to invent. A demonstrated `Rehome`/ABI limitation stops the task for a recorded decision — no silent `Create`-on-Weak, no `same_ref_type` weakening, no new ABI by stealth.
- **Restricted path vs. staged branch (Task 2 Step 3)** is the one genuine mechanism choice; its cost is that corpus fixtures cannot enter the public corpus until Part 5. Whichever mechanism wins, the invariant is fixed: public gate removal is last, verifier always on.
- **Arena grouping vs. exact counts.** Construction groups pool objects into one logical arena, so `arenas_destroyed` exact values are grouping-dependent. Assert `> 0` + program-level observables in corpus fixtures; reserve exact counts for the generated-safepoint harness where the shape is controlled.
- **`Weak` upgrade "during collection"** (Task 9) is interpreted, not literal — collection happens inside safepoint polls where no Bork guard runs. If the owner wants a stronger statement, it belongs to a runtime-level test (level B, #438 territory), not this issue.
- **Scoped publication verdict** (Task 10) is whatever the merged compiler does (error vs. promotion); pinning it must not become a licence to change escape rules inside #443.
- **Perf is not claimed.** #397's gate G2 asked for no behaviour/perf change on the 0%-`Ref` corpus; this plan proves behaviour (strict legacy equivalence) and explicitly does not benchmark. Say so in the PR (`Not claimed` below).
- **Open question for the owner:** the `Capability::AdaptiveRef` end state (Task 14) — keep-idle vs. remove variant. Recommendation is recorded in Tasks 4/14; either is acceptable if swept consistently.

## Not claimed

Executable `Ref` enabling claims: the level-C scenarios of #443 run as built programs across Off/Tracing/Tracing+EAGER on release and debug runtimes with per-fixture expected outcomes, A5 holds at language level for those programs, and the public gate is removed only after that record exists. It does **not** claim: `when` over `Ref`; Policy R/hybrid (#392), SmallArena (#393) or adaptive triggers (#394); stack maps, background or cross-thread collection; a public `collect()`; exact arena-destruction counts outside the controlled harness; or performance. Any #443 box without a recorded run stays unticked, any scenario blocked by #440 stays listed as blocked (and blocks activation), and the issue closes only when every box has its run.

## Revision record

Revised after review ("revision required before implementation"; goal, Policy T baseline, level-C coverage, #440 triage and scope restrictions approved). Changes: conversions now lower as `RefOp::Rehome` with destination-typed `adaptive` (runtime `rehome()` handles `None`/expired Weak/pin/reclassification; no `Create` on Weak payloads; no `same_ref_type` weakening) with an explicit ownership/provenance contract and a full conversion matrix (Task 3); planner/executable parity incl. `promote_unknown` and `RetOrigin` (Tasks 2–4); public activation staged last behind a restricted path, verifier always on (Tasks 2, 4, 14); universal `backward_seen=1` replaced by per-fixture expectation rows incl. genuine no-gate controls (Tasks 7–8, 10–11); Off/Tracing/Tracing+EAGER × release/debug matrix with RFC §3.5 configuration-dependent outcomes and no blanket `outstanding=0` under Off (Task 11); Weak timing proven via safepoint placement + poll counts, resurrection-before-collection only (Task 9); `BufGrow` protocol mutations corrected to its real obligations — zeroing, ledger relocation, trace registration, adaptive classification, overwrite cleanup (Task 10); emission-level gate pinning and `AdaptiveTaint`/frontend-lifetime audit (Tasks 5–6); `MatchRef` restriction preserved, #392/#393/#394 kept out of scope.

## Baseline (recorded)

On `origin/main` 6be6870 (debug build, `--features codegen`):

- `bork build programs/build_fail/adaptive_refs/not_lowered.bork`: exit 1, `error: codegen: the adaptive Ref<T> is not supported by codegen yet (RFC 0008, M3)`.
- `programs/check/adaptive_refs/conversions.bork`: type-checks (exit 0), `bork build` exit 1 with the same diagnostic.
- `--test adaptive_publication`: 82 passed, 0 failed.
- `--test programs` (`programs_corpus_build_tracing_eager`, `programs_corpus_equivalence_between_off_and_tracing_eager`, `programs_corpus_check_and_check_fail`): 3 passed, 0 failed (125s). Not re-checked here: `backward_seen=0` per legacy program.

## Task 2 answers (recorded, from code on 6be6870)

**1. Rehome contract.** `rehome()` (`crates/bork_runtime/src/refs.rs:201`): `None` source -> `None`, no arena touched; live Weak -> `weak_upgrade_internal` + `TempPin` ledger, `create_ref(new_source, .., adaptive)`, then pin released; expired Weak -> `None`; Strong/Back -> `create_ref` directly. `create_ref` asserts both arenas alive and reclassifies (`classify_with(source, target, adaptive)`), so `Create` on a Weak payload is wrong. `Rehome` does not consume `value` (source drops through its own `RegisterDrop`). Verifier (`src/mir/verify.rs:459-474`): `Rehome` dst must be a Temp, `adaptive` must match the slot type, and it is the only op allowed to change the reference type. **Owner for a conversion = `self.sink.clone()`**, the same `source` `ref_create` uses (`src/mir/build/refs.rs:120`); `materialize` (`place.rs:188`) uses `adaptive: t.is_adap_ref(ty)` of the destination type.

**2. Planner divergence (real).** Planner mode lowers conversions to `RefOp::Clone`: `clone_origins` + `local_lease` (`plan.rs:867`), and `promote_unknown` treats an unresolved `Clone` read as unresolved (`plan.rs:1155`). `RefOp::Rehome` uses `origins(value)` + `confine(owner, ..)` (`plan.rs:877`) and has no unresolved-read rule. Switching conversions to `Rehome` therefore changes placement for field-derived / returned / generic-instance sources unless `promote_unknown` also matches `Rehome`. Task 3 pins this with regressions before the change; Task 4 extends the `promote_unknown` read rule to `Rehome` (`lease.rs:2453` already treats both alike).

**3. Restricted path: (b), a process-level opt-in.** Candidate (a) is rejected: `Mode::Planner` bodies carry no memory plan, so they are not executable. (c) cannot be tested by the public `bork` binary harness. Chosen: `BORK_EXPERIMENTAL_ADAPTIVE_REF=1` makes `Mode::Plan` skip `check_no_adaptive_ref` and lets the `expr.rs` arm lower conversions; default off, public gate unchanged, **`verify_executable_with` still runs** (`src/codegen/llvm/mod.rs:82`). Fixtures live in `programs/adaptive_refs_pending/` (outside the public corpus) and move to `programs/build/adaptive_refs/` in Part 5. The env var and its reads are deleted in Part 5.
