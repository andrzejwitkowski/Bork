# #450 Public Activation of Executable Adaptive `Ref<T>` Implementation Plan (Task 14 of #443)

> **For agentic workers:** Use subagent-driven-development or execute task-by-task. Checkboxes (`- [ ]`) track progress.

**Goal:** Remove the temporary `BORK_EXPERIMENTAL_ADAPTIVE_REF` opt-in and the public `Capability::AdaptiveRef` gate, move the 32 level-C fixtures (plus the former `not_lowered` build-fail sample) into the public corpus at `programs/build/adaptive_refs/` (33 fixtures), and record acceptance evidence for #443 with actual commands/exit codes — leaving no experimental bypass and no weakened check. Prove all eight adaptive shapes execute through the public path (monomorphization, production MIR, executable verifier, LLVM emission, CLI run); prove `when` over `Ref` (`MatchRef`) stays rejected.

**Architecture:** The enabling half already exists on `origin/main`: `Mode::Plan` is the only executable mode, `build_each` rejects adaptive `Ref<T>` through `check_no_adaptive_ref` unless the process sets `BORK_EXPERIMENTAL_ADAPTIVE_REF=1` (`Mode::PlanOptIn`), and `ArenaToRef`/`RefToArena` lower to `RefOp::Rehome` only when `FnBuilder::lowers_adaptive()` is true (everything except `Mode::Plan`). Removal collapses `PlanOptIn` back into `Plan`, makes conversion lowering unconditional, deletes the now-unreferenced `Capability::AdaptiveRef` variant, and moves the fixtures so the *public* `bork build` CLI and the existing restricted-path matrix harness (`tests/adaptive_optin.rs`, renamed `tests/adaptive_refs.rs`) exercise the same code. `tests/programs.rs` partitions the corpus honestly: legacy fixtures keep strict Off/Pending/Eager equivalence and zero collector activity; adaptive fixtures are asserted only by the per-row matrix harness (their outcomes legitimately depend on the collector configuration and they open the backward gate by design). The full executable verifier (`verify_executable_with` at emission) stays on everywhere.

**Tech Stack:** Rust compiler (`src/mir/build/{mod,expr}.rs`, `src/mir/capability.rs`, `src/mir/tests.rs`, `src/codegen/llvm/mod.rs`, `src/typeck/tests/adap_ref.rs`), Bork corpus (`programs/build/adaptive_refs/`, `programs/check/adaptive_refs/`), test harnesses (`tests/programs.rs`, `tests/adaptive_refs.rs` (renamed from `adaptive_optin.rs`), `tests/adaptive_timing.rs`, `tests/adaptive_mutations.rs`, `tests/adaptive_analyses.rs`, `tests/adaptive_publication.rs`, `tests/mir_build.rs`), golden snapshots (`tests/golden/**`), docs (`docs/rfcs/0008-adaptive-references.md`, `docs/rfcs/0006-mir.md`, `docs/type-system/inventory.md`).

**Spec:** issue #450 (Task 14 of the accepted plan `docs/superpowers/plans/2026-12-12-443-enable-adaptive-ref.md`), parent #443, level-C parent #397, readiness record `docs/superpowers/plans/2026-12-14-449-evidence.md` (Task 13: READY FOR #450, Level-C scope), `AGENTS.md` (test throttling, review-thread rule, whole-`--lib` rule).

**Base:** `origin/main` at `a3b1b7cd6e4336b4de50fb9e1c6192f89cad9f36` (checked 2026-12-14; contains #445, #446 fix, #447/#451, #452/#453, #448/#454, #449/#456). The local checkout at plan time is `feat/418-p3-followup` with uncommitted edits and untracked patches — **do not build on it**. Create a fresh worktree from `origin/main`:

```bash
git -C ~/projects/Bork worktree add ~/projects/Bork-450 -b feat/450-adaptive-ref-activation origin/main
cd ~/projects/Bork-450
```

## Global Constraints

- **Prerequisites are an acceptance gate, not an assumption.** At plan time (2026-12-14) GitHub shows #447 and #452 CLOSED, but #446, #448, #449, #443 still OPEN even though their PRs are merged and #449 records “READY FOR #450 (Level-C acceptance scope)”. #450's body requires #447, #448, #449, #445 and #446 all accepted before public activation. Task 0 records the issue states; the PR stays **draft** until the owner records that acceptance. The gate removal is the final accepted change — never merged earlier.
- **No experimental bypass survives.** After this PR, no `BORK_EXPERIMENTAL_ADAPTIVE_REF` read, no `Mode::PlanOptIn`, no `check_no_adaptive_ref`, no public build rejection mentioning adaptive `Ref<T>`. `verify_executable_with` stays on at emission; `MatchRef` (`when` over `Ref`) stays the only adaptive-related rejection (`src/mir/build/own.rs`).
- **Capability end state (decision recorded here; owner may veto in review):** **remove** `Capability::AdaptiveRef` and its variant/ALL entry/id/message, because after the gate and the unreachable conversion arm are deleted **no site returns it**; a kept-idle variant would keep a false "not supported by codegen yet" diagnostic string in the user-facing table. The alternative (keep-idle) is rejected for that reason. If the owner prefers keep-idle, keep only the enum variant/message with a comment and no rejection site, and adjust Task 4 accordingly; every other task is unchanged.
- **No vacuous passes / per-fixture expectations.** `ROWS` in the matrix harness remains the single source of truth (33 adaptive fixtures after adding `not_lowered.bork`): each row keeps its exact `(exit, stdout, adaptive, hidden, ordered, min_collections, min_destroyed, retained_off, collected)` expectations, the gate opens on `adaptive || hidden` backward leases (preserved as-is), and the matrix covers exactly 33 × 2 runtimes × 3 collector configurations = 198 unique keys (the plain control `s34c_plain_no_adoption.bork` is already one of the 33). The harness asserts one row per on-disk fixture, rejects duplicates, and asserts the 198-key set. Legacy corpus assertions stay strict **and** are guarded by the exact recorded baseline legacy fixture **path set** (`tests/legacy_build_corpus.txt`): legacy and adaptive sets must be disjoint, their union must cover the complete public build corpus, and every adaptive fixture must have exactly one `ROWS` entry. The snapshot is migration evidence, not a permanent freeze — intentional growth updates the snapshot with recorded evidence.
- **Paired controls / mutations as evidence (reverted before commit).** Task 9 records compileable, killed mutants: (M1) conversion lowered as cross-type `Clone` → the executable verifier rejects with “only a Rehome converts” and `emit_module_from` returns `invalid MIR`, killed by the cross-type-Clone negative test, `executable_path_accepts_adaptive_ref`, and `mir_build corpus_builds_and_verifies`; (M2) temporary re-insertion of an equivalent adaptive rejection (using an existing `Capability` variant with the old diagnostic text — the removed variant must not be referenced) → killed by named public-path tests; plus re-running the existing #447/#448 mutation and timing tests unchanged. A compile error is not a killed mutation. PR body lists mutation → killed-by-test.
- **Policy T only.** No Policy R/hybrid, SmallArena, adaptive triggers (#392/#393/#394), no public collection API (§3.6), no `MatchRef` expansion. `when` over `Ref` stays rejected.
- **Tests throttled per `AGENTS.md`:** `export LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu`, `LLVM_SYS_231_PREFIX=/home/enrju/llvm23-prefix/usr/lib/llvm-23`, `nice -n 19 cargo test -j1 --features codegen ... -- --test-threads=1 > /tmp/log 2>&1`; narrow targets first; whole `--lib` before pushing; golden targets re-run (and re-blessed) after any fixture header/comment change (spans move).
- **GitHub writes only with the owner's go-ahead:** prepare #443/#450 comment text and tick lists; post/tick/close only after approval. No agent-initiated issue/PR edits during implementation except opening the draft PR for review when the owner asks.
- **Evidence discipline:** every number in the PR body/evidence file comes from a logged run (`test result: ok. N passed`, exit code, stats/audit line). No “addressed” without SHA/issue; no vacuous passes; unticked obligations stay unticked with blocker named.

## Site inventory (recorded on base `a3b1b7c`)

- Opt-in read/mode: `src/mir/build/mod.rs` (`adaptive_ref_opt_in`, `build_function_results_with`, `Mode::PlanOptIn`, `check_no_adaptive_ref` at :141, call at :186, `lowers_adaptive` at :606, `neutral()` at :602); `src/mir/build/expr.rs:67-78` (`if self.lowers_adaptive()` arm + fallback `Err(Capability::AdaptiveRef)`).
- Capability: `src/mir/capability.rs` (variant :23, ALL :41, id :59, message :79); `src/mir/tests.rs:190` id list; `tests/mir_build.rs:75` expected `("adaptive-ref", [...])`; `src/typeck/tests/adap_ref.rs::codegen_gate_rejects_adaptive_ref_wherever_it_hides`; `tests/adaptive_publication.rs::executable_path_still_rejects_adaptive_ref`.
- Harnesses with `BORK_EXPERIMENTAL_ADAPTIVE_REF` / fixture paths: `tests/adaptive_optin.rs` (head + `mod cli`, `ROWS`, env in `build()` and `every_fixture...`), `tests/adaptive_timing.rs` (`opt_in()` + env on `main_mir`/`main_mir_text`), `tests/adaptive_mutations.rs` (`build_function_results_with(.., true)`, path), `tests/adaptive_analyses.rs:142` (`"adaptive_refs_pending"`), `src/codegen/llvm/mod.rs:273` (`build_function_results_with` in `emission_verifies_opt_in_adaptive_bodies`), `tests/generated_safepoint.rs:4` (comment only).
- Fixtures: 32 `.bork` files in `programs/adaptive_refs_pending/` (line 1 headers say “opt-in path only: BORK_EXPERIMENTAL_ADAPTIVE_REF=1”, except `s34c_plain_no_adoption.bork`); `programs/build_fail/adaptive_refs/not_lowered.bork` (`// diag: adaptive \`Ref<T>\` is not supported by codegen yet`); `programs/check/adaptive_refs/conversions.bork` (type-checks; currently listed as unsupported in `tests/mir_build.rs`).
- Goldens covering the fixtures/paths: `tests/golden/arena_report.txt` and `tests/golden/hover.txt` (contain `programs/adaptive_refs_pending/` and `build_fail/adaptive_refs/not_lowered.bork`); `memory_plan.txt`, `hir_types.txt`, `mono_instances.txt`, `mir_layout.txt`, `mir/` walk `programs/build` (they gain the moved fixtures); `hir_adaptive_refs.txt` unaffected.
- Docs: `docs/rfcs/0008-adaptive-references.md` lines 692, 865 (A1), 866 (A2), 869 (A5), 911; `docs/rfcs/0006-mir.md:201` capability table row and corpus paragraph; `docs/type-system/inventory.md:22`; comments `src/hir/mod.rs:370`, `src/typeck/tests/adap_ref.rs:1`, `src/mir/build/mod.rs`, `tests/*` headers.
- No `docs/references.md` text says “front end only” at this base (only `ArenaRef<T>`); record that check result rather than inventing an edit.

---

## Task 0: Base, worktree, prerequisite record (no code)

**Files:** none changed; record in this plan's `## Baseline (recorded)` section and the PR body.

- [ ] **Step 1:** Create the worktree from `origin/main` exactly as shown in **Base**; `git log --oneline -3`, `git rev-parse HEAD` → `a3b1b7c…` (or newer if main advanced; record the SHA used).
- [ ] **Step 2:** Record issue states into the plan: `gh issue view 447 --json state,title` … for 446, 447, 448, 449, 445 (PR), 452, 443, 450. Note explicitly which are accepted/closed and that #446/#448/#449 are still OPEN at plan time → owner acceptance required before merge.
- [ ] **Step 3:** Confirm the environment is clean: `env | grep -c BORK_EXPERIMENTAL_ADAPTIVE_REF` → 0; `ls ~/llvm23-prefix/usr/lib/llvm-23` exists; `clang --version`.
- [ ] **Step 4:** Commit only when this plan file itself is added to the repo (`docs: #450 implementation plan`).

## Task 1: Baseline on `origin/main` (recorded evidence)

**Files:** none changed; append results to `## Baseline (recorded)`.

- [ ] **Step 1 (public gate refused):** build `bork` once (`nice -n 19 cargo build -j1 --features codegen --bin bork`) and run:
  `env -u BORK_EXPERIMENTAL_ADAPTIVE_REF ./target/debug/bork build -o /tmp/b450-rooted programs/adaptive_refs_pending/rooted_cycle_abc.bork; echo $?`
  Expected: non-zero, stderr contains `adaptive \`Ref<T>\` is not supported by codegen yet (RFC 0008, M3); use \`ArenaRef<T>\``.
- [ ] **Step 2 (opt-in still works):** same command with `BORK_EXPERIMENTAL_ADAPTIVE_REF=1` → exit 0, binary produced; run it with collector off → stdout `1\n2\n3\n1\n2\n3\n`, exit 0.
- [ ] **Step 3 (pinned legacy corpus size):** run the legacy equivalence target once and record its printed count line:
  `nice -n 19 cargo test -j1 --features codegen --test programs programs_corpus_equivalence_between_off_pending_and_eager -- --test-threads=1 --nocapture > /tmp/b450-baseline-equiv.log 2>&1`
  Expected line: `corpus equivalence (debug=false): N programs compared, M printed collector stats, K expected aborts`. Record **N** as `LEGACY_BUILD_PROGRAMS` for Task 7 and the SHAs of the run.
- [ ] **Step 4 (capability list baseline):** `nice -n 19 cargo test -j1 --features codegen --lib capability_ids_match_rfc_3_10 -- --test-threads=1` → PASS (14 ids incl. `adaptive-ref`).
- [ ] **Step 5:** Commit nothing; evidence goes into the PR body and the plan's Baseline section.

## Task 2: Flip gate tests to the positive public form first (RED)

**Objective:** write the tests that must pass after activation, and prove they fail on base for the right reason (the gate, not a compile error).

**Files:**
- Modify: `tests/adaptive_publication.rs` (replace `executable_path_still_rejects_adaptive_ref` at :110)
- Modify: `src/typeck/tests/adap_ref.rs` (replace `codegen_gate_rejects_adaptive_ref_wherever_it_hides` at ~:161; assert monomorphization succeeds explicitly — `gate` returns an empty list when monomorphization fails, so `messages.is_empty()` alone is not proof)
- Modify: `tests/adaptive_optin.rs` → `tests/adaptive_refs.rs` (replace `default_build_rejects_adaptive_ref_and_opt_in_accepts_it` at :29)
- Create: `tests/adaptive_shapes.rs` — real public execution of all eight original shapes: successful frontend check, successful monomorphization, production executable MIR (`build_program`), zero `verify_executable_with` findings, successful `emit_module_from`, public CLI `bork build` (no opt-in) and execution with observed stdout/exit per shape (local `11`, param `5\n99`, field `3`, enum payload `4`, Vec element `2`, closure capture `6`, generic instance `7`, conversion `8\n8`). Also explicit `MatchRef` rejection (in-process `MatchRef` error + public CLI diagnostic “`when` over a `ArenaRef`”) and a cross-type `Clone` negative test (verifier finding “only a Rehome converts” + emission `invalid MIR`).

**Step 1: `tests/adaptive_publication.rs`**

```rust
#[test]
fn executable_path_accepts_adaptive_ref() {
    let (mono, tcx) = mono_of(&format!("{NODE}fun main() {{ val n = Node(1)\n val a: ArenaRef<Node> = n\n val r: Ref<Node> = a }}"));
    let bodies = bork::mir::build::build_program(&mono, &tcx).expect("the executable build lowers adaptive Ref<T>");
    let main = bodies.iter().find(|b| b.name == "main").expect("main");
    let text = bork::mir::print::print_body(main, &tcx);
    assert!(text.contains("ref_rehome_adaptive owner=current"), "widen must rehome with the destination's kind:\n{text}");
}
```

**Step 2: `src/typeck/tests/adap_ref.rs`** — keep the same eight shapes (local, parameter, class field, enum payload, Vec element, closure capture, generic instance, conversion) and assert the gate now accepts all of them:

```rust
#[test]
fn codegen_gate_accepts_adaptive_ref_shapes() {
    let decl = "class Node {\n    id: i32\n}\n";
    for (what, source) in [
        // …the same eight (what, source) cases as before, unchanged…
    ] {
        let messages = gate_messages(&source);
        assert!(messages.is_empty(), "{what}: {messages:?}");
    }
}
```

**Step 3: `tests/adaptive_optin.rs` head test**

```rust
#[test]
fn default_build_accepts_adaptive_ref() {
    let (mono, tcx) = mono_of(CONVERT);
    let results = bork::mir::build::build_function_results(&mono, &tcx).expect("the default build lowers adaptive Ref<T>");
    assert!(results.iter().all(Result::is_ok), "{:?}", results.iter().filter_map(|r| r.as_ref().err()).collect::<Vec<_>>());
}
```

(import `build_function_results`; keep `build_function_results_with` only until Task 3 removes it.)

**Step 4: Run to verify failure**

```bash
export LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu
nice -n 19 cargo test -j1 --features codegen --lib codegen_gate_accepts_adaptive_ref_shapes -- --test-threads=1
nice -n 19 cargo test -j1 --features codegen --test adaptive_publication executable_path_accepts_adaptive_ref -- --test-threads=1
nice -n 19 cargo test -j1 --features codegen --test adaptive_optin default_build_accepts_adaptive_ref -- --test-threads=1
```

Expected: all FAIL with `Unsupported(AdaptiveRef)` / the “adaptive `Ref<T>` is not supported” diagnostic (or panic on `expect`), **not** a build/compile error.

**Step 5:** Commit `test: expect the public adaptive Ref path to accept conversions (#450)`.

## Task 3: Remove the opt-in and the `Mode::Plan` gate (GREEN)

**Objective:** make Task 2 green by deleting the temporary bypass, with no change to planner/lifetime semantics.

**Files:**
- Modify: `src/mir/build/mod.rs`
- Modify: `src/mir/build/expr.rs`
- Modify: `src/codegen/llvm/mod.rs` (test caller at :273)
- Modify: `tests/adaptive_mutations.rs`, `tests/adaptive_optin.rs` (call sites only in this task)
- Modify: `src/hir/mod.rs:370` (comment)

**Step 1: `src/mir/build/mod.rs`**

- `build_function_results` becomes:

```rust
pub fn build_function_results(mono: &Mono, tcx: &TyCtx) -> Res<Vec<Res<Body>>> {
    build_each(mono, tcx, Mode::Plan)
}
```

- Delete `adaptive_ref_opt_in()`, `build_function_results_with(...)`, the whole `check_no_adaptive_ref` function, and in `build_each` delete:
  `if mode == Mode::Plan { check_no_adaptive_ref(mono, tcx)?; }` and its three-line comment.
- In `Mode`: delete the `PlanOptIn` variant and its doc line. `neutral()` returns to `!matches!(self.mode, Mode::Plan)`. Delete `lowers_adaptive()` (its only caller loses the guard in Step 2).
- Update docs that mention the gate/opt-in: `build_program_for_planner` (“Never executable: `Mode::Plan` still rejects `Ref<T>`…” → say it is the neutral planner entry point and conversions lower the same way in every mode).

**Step 2: `src/mir/build/expr.rs:66-78`** — collapse to one unconditional arm:

```rust
// A conversion re-creates the handle in the sink arena with the destination's kind (`Rehome`: `None` and an
// expired `Weak` give `None`, a live `Weak` is upgraded under a pin), never a `Clone` across types.
HirExprKind::ArenaToRef(inner) | HirExprKind::RefToArena(inner) => {
    let src = self.expr(inner)?;
    let dst = self.temp(e.ty);
    let owner = self.sink.clone();
    let adaptive = self.tcx.is_adap_ref(e.ty);
    self.stmt(StmtKind::Ref(RefOp::Rehome { dst: Place::local(dst), owner, value: src, adaptive }), span, Some(e.id));
    Ok(Operand::Move(Place::local(dst)))
}
```

Delete the old fallback `Err(BuildError::unsupported(Capability::AdaptiveRef, span))` arm. Keep the `Capability` import — it still serves `ObjectEquality`, `FieldAccess` and `IndirectCall` in the same file.

**Step 3: callers of `build_function_results_with`**

- `src/codegen/llvm/mod.rs:273`: `build_function_results_with(&mono, &tcx, true)` → `build_function_results(&mono, &tcx)`; rename test `emission_verifies_opt_in_adaptive_bodies` → `emission_verifies_adaptive_bodies`, update its doc comment (“opt-in adaptive bodies” → “adaptive bodies”).
- `tests/adaptive_mutations.rs`: import/call → `build_function_results(&mono, &tcx)`, doc comment drops “only this test builds the opt-in”.
- `tests/adaptive_optin.rs`: `both_modes` → `build_function_results(&mono, &tcx)`; delete the old head test name if still present.

**Step 4: `src/hir/mod.rs:370`** comment: “No lowering yet (#386 is front-end only)” → “Lowered as `RefOp::Rehome` by the planner and the executable builder.”

**Step 5: Run**

```bash
nice -n 19 cargo test -j1 --features codegen --lib codegen_gate_accepts_adaptive_ref_shapes -- --test-threads=1   # expect PASS
nice -n 19 cargo test -j1 --features codegen --lib emission_verifies_adaptive_bodies -- --test-threads=1         # expect PASS
nice -n 19 cargo test -j1 --features codegen --test adaptive_publication executable_path_accepts_adaptive_ref -- --test-threads=1  # PASS
nice -n 19 cargo test -j1 --features codegen --test adaptive_optin default_build_accepts_adaptive_ref -- --test-threads=1          # PASS
```

Risk gate: if any of the eight shapes in `codegen_gate_accepts_adaptive_ref_shapes` fails for a reason other than the removed gate (e.g. a field/Vec/closure/generic lowering gap), **stop** — that is a real soundness/feature gap in #443 scope; fix it here with a named regression, never delete the shape from the test.

**Step 6:** Commit `feat: remove the BORK_EXPERIMENTAL_ADAPTIVE_REF opt-in and the Mode::Plan adaptive gate (#450)`.

## Task 4: Remove `Capability::AdaptiveRef` and sweep its assertions

**Files:**
- Modify: `src/mir/capability.rs` (variant, `ALL` → `[Capability; 13]`, `id()`, `message()`)
- Modify: `src/mir/tests.rs:190` (id list without `"adaptive-ref"`)
- Modify: `tests/mir_build.rs:75` (drop the `("adaptive-ref", …)` entry from `expected`)
- Modify: `docs/rfcs/0006-mir.md:201` (drop the capability table row)
- Modify: `docs/type-system/inventory.md:22` (row: adaptive `Ref<T>` is executable; point at `programs/build/adaptive_refs` + `tests/adaptive_refs.rs`; drop “front end only”/“gate rejects”)
- Modify: `src/typeck/tests/adap_ref.rs:1` header comment

**Step 1:** Apply deletions; `src/mir/build/expr.rs` no longer imports `Capability` if unused; verify `git grep -n "Capability::AdaptiveRef\|adaptive-ref\|check_no_adaptive_ref\|PlanOptIn\|BORK_EXPERIMENTAL_ADAPTIVE_REF" -- src tests docs ':!docs/superpowers/plans'` → no hits (expected leftovers only in historical plan/evidence docs under `docs/superpowers/plans/`, which stay untouched).

**Step 4: Run**

```bash
nice -n 19 cargo test -j1 --features codegen --lib capability_ids_match_rfc_3_10 -- --test-threads=1   # PASS, 13 ids
MIR_VERBOSE=1 nice -n 19 cargo test -j1 --features codegen --test mir_build corpus_builds_and_verifies -- --test-threads=1 --nocapture
```

Expected for `mir_build`: PASS; **before moving the pending fixtures** the two previously capability-rejected programs now build (`programs/check/adaptive_refs/conversions.bork` + `programs/build_fail/adaptive_refs/not_lowered.bork`): measured count `built 485, pending 0` on `a3b1b7c` (base count 483); `actual == expected` with no `adaptive-ref` key. **After Task 5's move**, `mir_build` gains the 32 moved pending fixtures and must report `built 517, pending 0` — measure and record both counts in the evidence file (do not assume).

**Step 4b: full shape proof (before moving fixtures so the public CLI is exercised on all shapes once the gate is gone):** run `tests/adaptive_shapes.rs`; every shape must pass the full in-process pipeline and the public CLI execution. The cross-type `Clone` negative test must fail with the named verifier finding and emission error. `MatchRef` must stay rejected. Any shape failure is a real gap — fix with a regression, never drop the shape.

**Step 3:** Commit `refactor: remove the now-unused Capability::AdaptiveRef and sweep its assertions (#450)`.

## Task 5: Move the fixtures into the public corpus and retire the build-fail sample

**Files (git moves + header edits):**
- Move: `programs/adaptive_refs_pending/*.bork` (32) → `programs/build/adaptive_refs/`
- Move: `programs/build_fail/adaptive_refs/not_lowered.bork` → `programs/build/adaptive_refs/not_lowered.bork` (rewritten as a positive fixture)
- Modify: header line 1 of all 31 adaptive fixtures; `s34c_plain_no_adoption.bork` header
- Modify paths: `tests/adaptive_analyses.rs` (`"adaptive_refs_pending"` → `"build/adaptive_refs"`), `tests/adaptive_mutations.rs`, `tests/adaptive_timing.rs`

**Step 1:**

```bash
git mv programs/adaptive_refs_pending programs/build/adaptive_refs
git mv programs/build_fail/adaptive_refs/not_lowered.bork programs/build/adaptive_refs/not_lowered.bork
rmdir programs/build_fail/adaptive_refs
```

**Step 2:** Rewrite `programs/build/adaptive_refs/not_lowered.bork`:

```bork
// WHAT THIS TESTS (#450, public executable path): the former `adaptive-ref` build-fail sample builds and runs with no opt-in.
// EXPECTED: stdout "" exit 0 in every configuration (a None Ref opens no backward lease).
class Node { id: i32 }
fun main(): i32 {
    val r: Ref<Node> = None
    return 0
}
```

**Step 3:** Header line 1 of the 31 fixtures: replace `, opt-in path only: BORK_EXPERIMENTAL_ADAPTIVE_REF=1)` with `, public executable path)`; in `s34c_plain_no_adoption.bork` replace `(#447; builds WITHOUT the opt-in: no \`Ref<T>\` appears)` with `(#447; plain control: no \`Ref<T>\` appears)`. Do **not** change any other fixture text (the EXPECTED lines and code stay byte-identical).

**Step 4:** Update path constants in `tests/adaptive_analyses.rs:142` (`"build/adaptive_refs"`), `tests/adaptive_mutations.rs` (`programs/adaptive_refs_pending` → `programs/build/adaptive_refs`), `tests/adaptive_timing.rs::fixture`. (The full harness rewrite is Task 6, committed together so no commit is left red.)

## Task 6: Rewrite the matrix harness for the public path

**Files:**
- Rename: `tests/adaptive_optin.rs` → `tests/adaptive_refs.rs` (`git mv`)
- Modify: `tests/adaptive_refs.rs` (head + `mod cli`)
- Modify: `tests/adaptive_timing.rs` (remove `opt_in()`, `env("BORK_EXPERIMENTAL_ADAPTIVE_REF","1")` on `main_mir`/`main_mir_text`, doc comment)
- Modify: `tests/adaptive_mutations.rs` (doc comment only after Task 3/5)

**Step 1: rename + header**

```rust
//! #443 / #450 executable adaptive `Ref<T>` matrix on the public path (no opt-in exists).
//! The full MIR verifiers (`verify_executable_with` at emission) still run on every build;
//! conversions lower to `RefOp::Rehome` typed by the destination (RFC 0008 3.3).
//! Tests that run built programs need the `codegen` feature and live in `mod cli`.
```

**Step 2: `mod cli` changes**

- `fixture(name)` → `programs/build/adaptive_refs`.
- `build(name, debug)` (no `opt_in` arg): remove the `BORK_EXPERIMENTAL_ADAPTIVE_REF` env branch entirely; keep `bork build [-g] -o bin fixture`.
- `Row`: delete `public_ok` and `blocked` fields and their doc comments; `const fn row(...)` no longer initialises them. (No row used `blocked`; `public_ok: true` was only `s34c_plain_no_adoption.bork`, which becomes an ordinary no-gate control row: `row("s34c_plain_no_adoption.bork", 0, "0\n", false)`.)
- `ROWS`: add `row("not_lowered.bork", 0, "", false)`. All 33 fixtures have exactly one row; no other expectation changes.
- `every_pending_fixture_has_one_row` → `every_adaptive_fixture_has_one_row`: read `programs/build/adaptive_refs`, sort, compare with sorted `ROWS` names (still asserts no duplicates, so 33 on disk == 33 rows).
- `opt_in_fixtures_match_their_rows_in_every_configuration` → `adaptive_fixtures_match_their_rows_in_every_configuration`: loop `for row in ROWS { for debug in [false, true] { let (built, bin) = build(row.fixture, debug); … for collector in [Off, Pending, Eager] { … } } }` — remove the `opt_in` loop and `blocked` branch. Report table header drops the `opt-in` column: `| fixture | build | collector | build exit | run exit | stdout | gc stats | lease audit |`; header text changes to `# #450 matrix execution report` and the command line names `--test adaptive_refs adaptive_fixtures_match`. Rename the evidence env vars to `BORK_ADAPTIVE_MATRIX_REPORT` / `BORK_ADAPTIVE_MATRIX_SHA` (only used by this test; document the rename in evidence).
- Delete `without_the_opt_in_every_fixture_is_rejected`; replace with:

```rust
#[test]
fn every_fixture_builds_through_the_public_cli() {
    for row in ROWS {
        let (out, bin) = build(row.fixture, false);
        assert!(out.status.success(), "{}: public build failed:\n{}", row.fixture, String::from_utf8_lossy(&out.stderr));
        assert!(bin.exists(), "{}: no binary produced", row.fixture);
    }
}
```

- `a_swapped_lease_class_is_detected`: `build(adaptive.fixture, true)` (new signature).
- `weak_live_to_ref_would_fail_with_a_plain_weak`: remove `.env_remove("BORK_EXPERIMENTAL_ADAPTIVE_REF")`.
- `an_escape_error_is_rejected_by_check_and_by_the_opt_in_build` → `an_escape_error_is_rejected_by_check_and_by_the_build`; drop the env var on `Command::new(bork())` (same expectations: `check` and `build` both report `declared inside a loop`).
- Add a regression that the retired sample cannot come back (the specific file, not the directory): `retired_not_lowered_build_fail_sample_stays_removed` asserts `programs/build_fail/adaptive_refs/not_lowered.bork` does not exist; other build-fail fixtures in that directory are legitimate.

```rust
#[test]
fn no_build_fail_adaptive_ref_fixtures_remain() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/build_fail/adaptive_refs");
    assert!(!dir.exists(), "{} must stay removed after #450", dir.display());
}
```

**Step 3: `tests/adaptive_timing.rs`** — delete `fn opt_in()`, its calls, and the two `env("BORK_EXPERIMENTAL_ADAPTIVE_REF", "1")` arguments; update the module doc (“Public AdaptiveRef stays gated: the opt-in only lifts the capability gate” → public path, no bypass).

**Step 4: Run**

```bash
nice -n 19 cargo test -j1 --features codegen --test adaptive_refs -- --test-threads=1 > /tmp/b450-adaptive-refs.log 2>&1
nice -n 19 cargo test -j1 --features codegen --test adaptive_timing -- --test-threads=1 >> /tmp/b450-adaptive-refs.log 2>&1
```

Expected: exit 0. `adaptive_refs` runs 33 rows × 2 runtimes × 3 collector configurations = 198 **unique** configuration keys (the plain control is one of the 33 public fixtures; no separate control configurations), `every_adaptive_fixture_has_one_row` passes (33 == 33), `every_fixture_builds_through_the_public_cli` passes, and the harness asserts the 198-key set with no duplicate `(fixture, runtime, collector)` tuple. Record the exact passed counts.

**Step 5:** Commit `test: move adaptive fixtures to programs/build/adaptive_refs; public-path matrix harness (#450)` (includes Tasks 5+6 so no commit has a failing harness; update Task 5's path edits here).

## Task 7: Partition the legacy corpus honestly in `tests/programs.rs`

**Objective:** keep legacy strict equivalence (`Off == Pending == Eager`, zero collector activity, `backward_seen=0`, audit zeros, full lease audit) over non-adaptive `programs/build/**`, and guard the partition by the exact recorded baseline **set of legacy paths** — not only a count, and not a permanent cap on corpus growth.

**Files:**
- Modify: `tests/programs.rs`
- Create: `tests/legacy_build_corpus.txt` (sorted relative paths of all `.bork` under `programs/build` at base `a3b1b7c`, generated by `git ls-tree -r --name-only origin/main programs/build | grep '\.bork$' | sort` — 428 legacy paths; the 33 adaptive fixtures are not in it)

**Step 1:** Add near `collect_bork_files`:

```rust
/// Adaptive `Ref<T>` fixtures live in `programs/build/adaptive_refs/` and are covered cell-by-cell by the
/// dedicated matrix harness (`tests/adaptive_refs.rs`): they open the backward gate by design and their
/// exit/stdout depend on the collector configuration, so the legacy strict-equivalence assertions below
/// must not see them.
fn in_adaptive_dir(path: &Path) -> bool {
    path.strip_prefix(programs_root().join("build/adaptive_refs")).is_ok()
}
```

**Step 2:** In `run_build_corpus`, `lease_audit_corpus`, and `corpus_equivalence` (each starts from `collect_bork_files(&programs_root(), &mut files)`), insert:

```rust
let adaptive = files.iter().filter(|(_, p)| in_adaptive_dir(p)).count();
assert!(adaptive > 0, "programs/build/adaptive_refs must exist and be non-empty");
files.retain(|(_, p)| !in_adaptive_dir(p));
```

In `corpus_equivalence`, assert every recorded legacy path was actually compared:

```rust
assert_eq!(compared, recorded_legacy_paths().len(), "every recorded legacy build fixture must be compared");
```

The snapshot is updated deliberately (with recorded evidence in the PR/issue) when a legacy fixture is added or removed — growth is allowed, silent drift is not. Add `adaptive_fixtures_partition_the_build_corpus` (always-run, no codegen needed): collect `Suite::Build`, partition by `in_adaptive_dir`, assert the adaptive set is exactly 33 fixtures, legacy ∩ adaptive = ∅, legacy ∪ adaptive = complete public build corpus, and the legacy set equals `tests/legacy_build_corpus.txt`. Every adaptive fixture has exactly one `ROWS` entry (asserted by `every_adaptive_fixture_has_one_row` in `tests/adaptive_refs.rs`). Keep `assert!(compared > 0 && with_stats > 0, …)`. Print `adaptive` skipped in the summary line (`… ({adaptive} adaptive fixtures skipped: see tests/adaptive_refs.rs)`) so the exclusion is visible in logs.

**Step 3:** Keep `programs_corpus_check_and_check_fail` untouched (it matches only `Suite::Check | CheckFail`; the moved fixtures are under `build`). No directives (`// exit:`/`// stdout:`) are added to adaptive fixtures — `ROWS` is the single source of truth (DRY).

**Step 4: Run**

```bash
nice -n 19 cargo test -j1 --features codegen --test programs -- --test-threads=1 > /tmp/b450-programs.log 2>&1
```

Expected: all tests PASS; equivalences report `compared == LEGACY_BUILD_PROGRAMS` and identical `with_stats`/aborts counts to Task 1 baseline; adaptive count = 33.

**Step 5:** Commit `test: keep legacy corpus equivalence strict and exclude the adaptive matrix fixtures explicitly (#450)`.

## Task 8: Re-bless and verify golden snapshots

**Files:**
- Modify (via bless): `tests/golden/arena_report.txt`, `hover.txt`, `memory_plan.txt`, `hir_types.txt`, `mono_instances.txt`, `mir_layout.txt`
- Add (via bless): `tests/golden/mir/adaptive_refs.txt` (new topic directory under `programs/build`; verify `mir_golden` creates it and removes nothing else)

**Step 1:** Run all **eight** golden targets with `BORK_BLESS=1` (headers/spans already final after Task 5), then re-run each without `BORK_BLESS` (including `hir_adaptive_refs_golden`, which must stay unchanged by this work):

```bash
for t in arena_report_golden hover_golden memory_plan_golden mir_golden mir_layout_golden mono_instances_golden hir_types_golden hir_adaptive_refs_golden; do
  BORK_BLESS=1 nice -n 19 cargo test -j1 --features codegen --test "$t" -- --test-threads=1 > /tmp/b450-bless-$t.log 2>&1 || { echo "BLESS FAILED $t"; break; }
done
for t in arena_report_golden hover_golden memory_plan_golden mir_golden mir_layout_golden mono_instances_golden hir_types_golden hir_adaptive_refs_golden; do
  nice -n 19 cargo test -j1 --features codegen --test "$t" -- --test-threads=1 > /tmp/b450-golden-$t.log 2>&1 || { echo "GOLDEN FAILED $t"; break; }
done
```

(First loop rewrites the snapshots with `BORK_BLESS=1`; second loop re-runs each **without** it and expects PASS; `hir_adaptive_refs.txt` has no diff.)

**Step 2: diff scope check (script, not eyeball).** All goldens are keyed by path: `== programs/...` blocks (`arena_report`, `mono_instances`, `mir_layout`, `mir/*`) or lines starting with `programs/...` (`hover`, `memory_plan`, `hir_types`). Assert that every changed/deleted entry belongs to the moved/removed fixtures and every added entry belongs to the new directory. Example check (adapt per file when keying on `== ` headers vs path prefixes):

```bash
python3 - <<'PY'
import subprocess, re
def blocks(text):
    out, cur = {}, None
    for line in text.splitlines(True):
        if line.startswith("== "):
            cur = line[3:].strip(); out[cur] = ""
        elif cur is not None:
            out[cur] += line
    return out
old = subprocess.check_output(["git", "show", "HEAD:tests/golden/arena_report.txt"], text=True)
new = open("tests/golden/arena_report.txt").read()
a, b = blocks(old), blocks(new)
moved = lambda k: k.startswith("programs/adaptive_refs_pending/") or k == "programs/build_fail/adaptive_refs/not_lowered.bork"
added = lambda k: k.startswith("programs/build/adaptive_refs/")
bad = [k for k in a if k in b and a[k] != b[k] and not moved(k)]
bad += [k for k in b if k not in a and not added(k)]
missing = [k for k in a if k not in b and not moved(k)]
assert not bad and not missing, (bad[:5], missing[:5])
print("arena_report: only adaptive entries changed; added", sum(added(k) for k in b), "removed", sum(moved(k) for k in a if k not in b))
PY
```

For line-keyed goldens (`hover`, `memory_plan`, `hir_types`) do the same keyed on the path prefix; for `mono_instances`/`mir_layout` key on `== path`; for `mir/`, `git status --porcelain tests/golden/mir` must show only `?? adaptive_refs.txt` (no existing topic touched). Record the script output; any non-adaptive change is a stop-and-investigate (guard/spans moved for legacy programs is unexpected — a fixture header edit can only move spans of its own file).

**Step 3:** `git diff --stat tests/golden` recorded in the PR/evidence; commit `test: regenerate goldens for adaptive fixtures in the public build corpus (#450)`.

## Task 9: Full validation, matrix report, mutation proofs

**Files:** add evidence `docs/superpowers/plans/2026-12-14-450-evidence.md` (pattern of `2026-12-14-448-evidence.md` / `449-evidence.md`); no production code changes expected.

**Step 1: run the complete suite set, one target at a time, throttled and backgrounded, with separate logs and actual exit codes per `AGENTS.md`** (every command starts with `export LD_LIBRARY_PATH=… LLVM_SYS_231_PREFIX=…; unset BORK_EXPERIMENTAL_ADAPTIVE_REF`; run in background with `nice -n 19`, `-j1`, `--test-threads=1`):

```bash
nice -n 19 cargo test -j1 --features codegen --lib > /tmp/b450-lib.log 2>&1
nice -n 19 cargo test -j1 --features codegen --test programs --test executable_gate --test generated_safepoint \
  --test adaptive_publication --test adaptive_shapes --test mir_build --test safepoint_gate --test adaptive_refs \
  --test adaptive_timing --test adaptive_mutations --test adaptive_analyses -- --test-threads=1 > /tmp/b450-tests.log 2>&1
nice -n 19 cargo test -j1 --workspace > /tmp/b450-workspace-no-codegen.log 2>&1        # default workspace, no codegen feature
nice -n 19 cargo test -j1 --workspace --features codegen > /tmp/b450-workspace-codegen.log 2>&1   # full workspace with codegen
(cd crates/bork_runtime && for f in "" "--features debug-runtime" "--release" "--release --features debug-runtime"; do
   nice -n 19 cargo test -j1 $f > "/tmp/b450-rt-$(echo "$f" | tr ' -' '__').log" 2>&1; done)
```

Then the named regression targets individually (CI's codegen job also runs `cargo test programs_corpus --features codegen`): `programs_corpus_build_and_build_fail`, `programs_corpus_debug_build_and_build_fail`, `programs_corpus_build_tracing_eager`, `programs_corpus_debug_build_tracing_eager`, `programs_corpus_lease_audit`, `programs_corpus_lease_audit_tracing_eager`, `programs_corpus_equivalence_between_off_pending_and_eager`, `programs_corpus_debug_equivalence_between_off_pending_and_eager`, `programs_corpus_check_and_check_fail` plus `adaptive_fixtures_partition_the_build_corpus`. Record per-target exit code + `N passed` lines and the `corpus equivalence … N programs compared` lines (legacy N must equal the 428-path snapshot; both debug and release).

**Step 2: matrix evidence report for the final head SHA** — remove any stale report first, then regenerate and verify it:

```bash
rm -f docs/superpowers/plans/2026-12-14-450-matrix-report.md
sha=$(git rev-parse HEAD)
BORK_ADAPTIVE_MATRIX_REPORT=docs/superpowers/plans/2026-12-14-450-matrix-report.md BORK_ADAPTIVE_MATRIX_SHA="$sha" \
  nice -n 19 cargo test -j1 --features codegen --test adaptive_refs adaptive_fixtures_match_their_rows_in_every_configuration -- --test-threads=1 > /tmp/b450-matrix.log 2>&1
python3 - <<'PY'
import re, subprocess
p = "docs/superpowers/plans/2026-12-14-450-matrix-report.md"
text = open(p).read()
rows = [l for l in text.splitlines() if l.startswith("| ") and ".bork" in l]
keys = {(c[0], c[1], c[2]) for l in rows for c in [tuple(x.strip() for x in l.strip("|").split("|"))]}
assert len(rows) == 198 and len(keys) == 198, (len(rows), len(keys))
sha = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
assert f"Tested SHA: `{sha}`" in text, "matrix report must name the exact tested SHA"
print("matrix report ok:", len(rows), "unique rows for", sha)
PY
```

Expected exit 0; report has exactly 198 unique `(fixture, runtime, collector)` rows (33 fixtures incl. plain control × 2 runtimes × 3 collector configurations), `backward_seen=1` only for rows with `adaptive || hidden`; `polls == collections`; `blocked=0`; legacy corpus (re-run above) still `backward_seen=0`. Record the python verification output and the exact tested SHA in the evidence file.

**Step 3: public CLI spot checks (no env var anywhere)**

```bash
cargo build -j1 --features codegen --bin bork
env -u BORK_EXPERIMENTAL_ADAPTIVE_REF ./target/debug/bork build -o /tmp/b450-rooted programs/build/adaptive_refs/rooted_cycle_abc.bork
BORK_ARENA_STATS=1 BORK_ADAPTIVE_GC=tracing BORK_ADAPTIVE_GC_EAGER=1 /tmp/b450-rooted; echo "exit=$?"
env -u BORK_EXPERIMENTAL_ADAPTIVE_REF ./target/debug/bork build -o /tmp/b450-conv programs/check/adaptive_refs/conversions.bork   # formerly rejected by the gate
```

Expected: rooted release build exit 0; run stdout `1\n2\n3\n0\n0\n0\n` and exit 0, gc stats non-zero polls==collections and `backward_seen=1`; conversions build exit 0.

**Step 4: mutations (all reverted before commit; record exact killing tests in evidence + PR body):**

- **M1 — conversion obligation (compileable):** temporarily replace the `Rehome` arm in `src/mir/build/expr.rs` with a cross-type `RefOp::Clone` (`RefOp::Clone { dst: Place::local(dst), src }`; the `Clone` variant has exactly these two fields). Build must succeed (MIR builds), and then: `tests/adaptive_shapes.rs::cross_type_clone_is_rejected_by_executable_verifier_and_emission` (the permanent negative test) fails because `verify_executable_with` reports “different reference types … only a Rehome converts” and `emit_module_from` returns `internal error: invalid MIR`; `adaptive_publication::executable_path_accepts_adaptive_ref` fails on the missing `ref_rehome_adaptive`; `mir_build::corpus_builds_and_verifies` fails with verifier findings. Revert; re-run all three PASS. This proves a cross-type `Clone` cannot pass the executable gate or LLVM emission.
- **M2 — the gate removal itself (compileable; must not reference the removed enum variant):** temporarily re-insert a copy of the old scan (`mentions(ty)` over class fields, enum payloads, signatures and body types; `resolve_types`) at the top of `build_function_results`, returning `Err(BuildError::Unsupported(Unsupported { capability: Capability::MatchRef, span, message: Some("adaptive `Ref<T>` is not supported by codegen yet (RFC 0008, M3); use `ArenaRef<T>`") }))` — an existing `Capability` variant with the old diagnostic text, so the mutant compiles. Run `--test adaptive_refs every_fixture_builds_through_the_public_cli`, `--test adaptive_shapes all_eight_shapes_verify_emit_and_execute_publicly`, `--test adaptive_publication executable_path_accepts_adaptive_ref`, `--lib codegen_gate_accepts_adaptive_ref_shapes`: expect all FAIL with the adaptive rejection/unsupported diagnostic (named tests kill the sabotage; a compile error would not count). Revert; re-run PASS.
- **M3 — previously established mutations and timing preserved:** `cargo test --features codegen --test adaptive_mutations --test adaptive_timing -- --test-threads=1` passes unchanged (T1/O1 mutants rejected with named findings; latch-poll omission mutation count drops by the latch count). Record pass lines; do not re-create #447/#448 evidence.

**Step 5:** Write `docs/superpowers/plans/2026-12-14-450-evidence.md`: environment (rustc/cargo/clang versions, SHA), per-target table (command, exit code, passed count, key printed lines), matrix summary, mutation table, honest scope. Commit `docs: #450 validation evidence and matrix report`.

## Task 10: RFC, plan and reference docs; end-state decision record

**Files:**
- Modify: `docs/rfcs/0008-adaptive-references.md` (§11.3 C closing paragraph at ~:692; §17.A5 row :869; A1 :865 / A2 :866 wording “stays gated”; § “A1 flag/symbol” paragraph :911)
- Modify: `docs/rfcs/0006-mir.md` (already dropped the capability row in Task 4; verify the corpus-check paragraph no longer mentions `adaptive-ref` and the table/list is consistent)
- Modify: `docs/superpowers/plans/2026-12-12-443-enable-adaptive-ref.md` (append `## Part 5 / #450 results (recorded)` status: done / not done / known limits; Capability end-state decision = removed variant; guard-upgrade interpretation; link evidence files)
- Verify (no edit unless text found): `docs/references.md` — at base no “front end only” Ref section exists; record that sweep result in the evidence file.

**Step 1:** RFC 0008 updates, wording grounded in the evidence file (link harness names + evidence file, no claim without a run):
- §11.3 C paragraph: replace “executable adaptive `Ref` stays gated, so no Bork program opens the backward gate yet … unexecuted and tracked in #443” with the level-C execution record: 33 public fixtures in `programs/build/adaptive_refs/`, matrix Off/Pending/EAGER × release/debug via `tests/adaptive_refs.rs`, shapes `adaptive_shapes.rs`, timing `adaptive_timing.rs`, T1/O1 `adaptive_mutations.rs` + `executable_gate`, gate/precision `mir_build`, `generated_safepoint`, `safepoint_gate`, `adaptive_publication`; list honest remaining limits (Policy R/hybrid #392, SmallArena #393, triggers #394, no public collect API, `when` over `Ref` = `MatchRef`, no thread-safe/concurrent collection, no performance claim, no universal verifier completeness, #440 five precision limitations remain open).
- §17.A5 row: `**Status: … Language-level validation DONE (#443 / #450):** …` naming the harnesses, matrix report and the result (all 198 unique configuration rows matched; legacy corpus strict equivalence over the 428 recorded legacy paths). Keep the §3.5.6/guard-upgrade interpretation stated in the parent plan (`Weak` upgrade “during collection” is the runtime’s documented pin semantics, proven by `adaptive_timing.rs`).
- A1/A2 rows and the §“A1” paragraph at :911: drop “adaptive executable lowering stays gated (`Capability::AdaptiveRef`)” and the “lowering tests feed planner-mode MIR” sentence; state the variant was removed at #450 and that the lowering tests now go through `build_program`/public CLI.
- The #443 acceptance record must **map every Level-C and A5 obligation** (each RFC §11.3 C mandatory case, each A5 scenario/row, each §3.4 example) to its actual run: fixture name + matrix report row + evidence section. A fixture count alone is not scenario acceptance; any obligation without a run stays unticked with its blocker named.

**Step 2:** Parent plan status section: tick Part 5 checkboxes only where evidence exists; list anything unticked with its blocker (per parent plan, any unticked box blocks activation). Keep #440 open and document its remaining conservative precision limitations accurately; do not claim they are fixed.

**Step 3:** Commit `docs: enable executable adaptive Ref in RFC 0008 and record #450 results (#443)`.

## Task 11: PR, review process, acceptance record, bookkeeping

**Files:** PR body; prepared comment text in the evidence file (post only after owner go-ahead).

- [ ] **Step 1:** Push the branch; open a **draft** PR `feat: enable executable adaptive Ref (#443)` from `feat/450-adaptive-ref-activation` into `main`. PR body: goal, scope, Capability end-state decision (removed), base SHA, files summary, evidence links (matrix report, evidence file), mutation table (M1/M2/M3), `Not claimed` list, prerequisite acceptance status from Task 0.
- [ ] **Step 2:** CI: check against the PR's **current head SHA** (`gh pr view <n> --json headRefOid`, `gh pr checks <n>`); expect the `codegen` job (`cargo test --workspace --features codegen`, `cargo test programs_corpus --features codegen`) and `build-and-test` job green. A push not registered by GitHub leaves old runs — verify the SHA.
- [ ] **Step 3:** Answer every review thread per `AGENTS.md` (`reviewThreads` GraphQL): fixed → reply SHA + resolve; wrong → concrete code rebuttal + resolve; deferred → issue number + resolve. Repeat after every push.
- [ ] **Step 4: prepare (do not post/tick yet) the #443 acceptance record:** a comment mapping every Level-C and A5 scenario from #443/#450 to its actual run (fixture row, matrix report line, evidence file section), the #440 readiness outcomes (unchanged: cases 1–5 still open, no fixture blocked), guard-upgrade interpretation, and the remaining-limits list. Prepare the tick list for #443 and the closing comments for #450/#443. No vacuous passes; any unticked box is named with its blocker.
- [ ] **Step 5: owner gate:** confirm formal acceptance of #446, #448 and #449 is **recorded on GitHub** by the owner and the PR is approved; only then mark the PR ready and merge. After merge: post the approved comments, tick the corresponding #443 boxes (copy the four Part issues’ accepted state), close #450 and then #443; reconcile #397 (level-C scope only) and leave #440 open with its five tracked limitations; do not claim unrelated scope complete. All GitHub writes occur only after explicit owner go-ahead.
- [ ] **Step 6 (verification of the merged state):** on `origin/main` at the merged SHA, re-check `gh pr checks` on that SHA and that the PR is merged; record the merge SHA in the evidence file.

## Verification (final, all throttled per `AGENTS.md`)

```bash
export LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu
export LLVM_SYS_231_PREFIX=/home/enrju/llvm23-prefix/usr/lib/llvm-23
unset BORK_EXPERIMENTAL_ADAPTIVE_REF
nice -n 19 cargo test -j1 --features codegen --lib > /tmp/bork-450-lib.log 2>&1                 # expect exit 0
nice -n 19 cargo test -j1 --features codegen --test programs --test executable_gate \
  --test generated_safepoint --test adaptive_publication --test adaptive_shapes --test mir_build --test safepoint_gate \
  --test adaptive_refs --test adaptive_timing --test adaptive_mutations --test adaptive_analyses \
  -- --test-threads=1 > /tmp/bork-450-tests.log 2>&1                                            # expect exit 0
nice -n 19 cargo test -j1 --workspace > /tmp/bork-450-workspace.log 2>&1                        # expect exit 0 (no codegen)
nice -n 19 cargo test -j1 --workspace --features codegen > /tmp/bork-450-workspace-codegen.log 2>&1  # expect exit 0
# runtime, both flavours (in crates/bork_runtime): dev, dev+debug-runtime, release, release+debug-runtime
# goldens (eight targets incl. hir_adaptive_refs_golden) after any header/comment change: BORK_BLESS=1, then re-run without BORK_BLESS
```

Every number in the PR body/evidence comes from these logs.

## Risks, tradeoffs, and open questions

- **Prerequisite acceptance is not yet formally recorded on GitHub** (#446, #448, #449 open at plan time, their PRs merged; #449 evidence says READY FOR #450). The plan implements and validates now, but activation merge waits for the owner’s acceptance record; this is the only external gate.
- **Latent shapes never built publicly before.** The eight shapes in `codegen_gate_accepts_adaptive_ref_shapes` (field, Vec element, closure capture, generic instance, signatures) were only gate-rejected earlier; after the gate falls they must build, pass the executable verifier and run through the CLI. If any fails, it is a real gap to fix with a regression — never removed from the list.
- **`Capability::AdaptiveRef` end state** is the parent plan’s open question; this plan chooses **remove** (no rejection site remains; keeping the stale message would mislead). Owner may override to keep-idle; Task 4 then keeps only the variant/message and the sweep stays otherwise identical.
- **Legacy corpus exclusion vs. coverage.** Excluding `programs/build/adaptive_refs/` from `tests/programs.rs` is required (adaptive fixtures legitimately open the gate and change stdout per configuration), but the exclusion is guarded by the exact recorded legacy path set (`tests/legacy_build_corpus.txt`: 428 paths), a disjoint/union/coverage partition test, the matrix harness’s 33-rows/198-keys assertions, and the `compared == recorded_legacy_paths().len()` check. Both legacy strictness and adaptive honesty are asserted, not one at the expense of the other. The snapshot is updated when fixtures are added deliberately, so it records migration evidence without capping growth.
- **Golden churn is expected and large** (every path-keyed golden gains 33 programs, `mir_golden` gains a topic file). Bless only after fixture headers are final; the diff-scope script guards against accidental legacy changes.
- **Renaming `tests/adaptive_optin.rs` → `tests/adaptive_refs.rs`** leaves historical #448/#449 evidence commands referencing the old target name; those files stay untouched as historical records. New evidence uses the new target name.
- **Perf is not claimed**; #397 G2 behaviour equivalence is proven by legacy corpus, not benchmarked. `#440` stays open with the five known precision limitations (no Level-C fixture blocked; cases 1–3 still rejected in their `executable_gate` regressions, 4–5 still reproduce in probes).

## Not claimed

Executable adaptive `Ref<T>` is public at the language MVP level: the 33 level-C fixtures build through the public `bork build` with no opt-in, run under Off/Pending/EAGER on release and debug runtimes with per-fixture expectations, the executable verifier stays on, and the legacy corpus keeps strict equivalence. This work does **not** claim: `when` over `Ref` (`MatchRef` unchanged, tested as rejected); Policy R/hybrid (#392), SmallArena (#393), adaptive triggers (#394); a public collection API; stack maps, background or cross-thread/concurrent collection; performance or performance equivalence; exact arena-destruction counts outside the controlled harness; universal verifier completeness; or resolution of the five #440 precision limitations (#440 stays open and accurately documented). Any prerequisite issue still not accepted, any unticked #443 obligation, or any validation failure blocks activation rather than lowering the bar.

## Baseline (recorded)

- Base commit `a3b1b7cd6e4336b4de50fb9e1c6192f89cad9f36` (`origin/main`); fresh worktree branch `feat/450-adaptive-ref-activation`.
- Issue states on 2026-12-14: #445 PR MERGED, #447 CLOSED, #452 CLOSED; #446, #448, #449 still OPEN (their PRs merged; formal acceptance required before activation merge); #443, #450, #440, #397 OPEN.
- Base code had the opt-in gate (`check_no_adaptive_ref` behind `BORK_EXPERIMENTAL_ADAPTIVE_REF=1`, `Mode::PlanOptIn`), the `Capability::AdaptiveRef` rejection arm and 14 capability ids; M2 below reproduces the old diagnostic on the mutated tree.
- Legacy build corpus snapshot: 428 `.bork` paths (`tests/legacy_build_corpus.txt` from `git ls-tree origin/main programs/build`), excluding the 32 pending fixtures and the former `build_fail/adaptive_refs/not_lowered.bork`.
- `mir_build` counts measured: after gate + variant removal before the fixture move `built 485, pending 0`; after the move `built 517, pending 0` (32 moved fixtures added; 517 − 485 = 32; base 483 + the two formerly rejected programs = 485). Logs `/tmp/b450-mir-before.keep`, `/tmp/b450-mir-after.log`.
- All validation numbers are in `docs/superpowers/plans/2026-12-14-450-evidence.md` and the 198-row matrix report `docs/superpowers/plans/2026-12-14-450-matrix-report.md`; the final tested revision is `5bd1e73d73e50ad9091430b409c4c67e1ed26a9f` (review follow-up: independent post-loop Weak observations in `weak_behind_loop_backedge.bork`, generic conversion in the shapes test, refreshed goldens; obligation map `2026-12-14-450-443-acceptance-map.md`).
