# Adaptive Ref Level-C scenarios (#447) Implementation Plan

> **For agentic workers:** Use `superpowers:executing-plans` or `superpowers:subagent-driven-development` to implement the checkboxes in order.

**Goal** — Prove adoption, reachability, collection and observation cleanup with executable Bork programs before enabling adaptive references publicly.

**Architecture** — Extend the seven Part 1 rows in `tests/adaptive_optin.rs`. Build each program twice through the production compiler and full executable verifier, then run each binary under three collector configurations. Use a surviving Weak witness and generated control flow to distinguish collection of the intended cycle from unrelated GC activity.

**Tech stack** — Bork, Rust integration tests, LLVM, Policy T, debug lease ledger.

**Spec** — [#447](https://github.com/andrzejwitkowski/Bork/issues/447), [accepted #443 Tasks 7–10](https://github.com/andrzejwitkowski/Bork/blob/e40aed15843798694b2a98bdf46a8b1fdfa0c220/docs/superpowers/plans/2026-12-12-443-enable-adaptive-ref.md), [RFC 0008 §§3.3–3.5, 11.3](../../rfcs/0008-adaptive-references.md).

## Global constraints

- [ ] Start from updated main containing [#445](https://github.com/andrzejwitkowski/Bork/pull/445) (merged as `6e611f8`). [#446](https://github.com/andrzejwitkowski/Bork/issues/446) was still open at planning time. Confirm resolution and run both escape regressions below before starting Part 2. Record the fixing SHA and any remaining discrepancy. Closing #446 is a separate owner decision, not a start condition for Part 2; passing both escape regressions is.
- Keep fixtures in `programs/adaptive_refs_pending/` and use `BORK_EXPERIMENTAL_ADAPTIVE_REF=1`. No planner MIR substitution, verifier exceptions, new collection API, MatchRef changes, Policy R, SmallArena or trigger changes.
- Record rejected sources, exact diagnostics and failing verifier rule in `docs/superpowers/plans/2026-12-12-447-evidence.md` for Part 4 / [#440](https://github.com/andrzejwitkowski/Bork/issues/440). Mark these blocked. An equivalent accepted rewrite needs the same ownership and timing proof. Part 3 owns consolidated A5 and exact poll counts. Part 5 owns public activation.

## Review focus

1. A hidden backward lease can open the gate without adaptive adoption (Task 1).
2. A plain control must pass the public compiler (Task 2).
3. An earlier region exit can collect before the intended backedge (Task 3).
4. A temporary copy can hide a missing container edge (Task 4).
5. Releasing one observation must leave the other usable (Task 5).

## Test commands

Run from the implementation checkout with clang on PATH. Wait for each logged command before starting the next. Use a unique label per invocation.

```bash
export LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu
logs=$(mktemp -d)
run_447() {
    local label=$1 status
    shift
    nice -n 19 cargo test -j1 --features codegen "$@" -- --test-threads=1 --nocapture > "$logs/$label.log" 2>&1 &
    wait "$!" && status=0 || status=$?
    printf '%s exit=%s\n' "$label" "$status"
    return "$status"
}
run_447 prerequisite --test adaptive_optin escape
```

Require both `an_escape_error_is_rejected_by_check_and_by_the_opt_in_build` and `escape_diagnostics_survive_an_adaptive_ref_in_the_same_function` to pass. For each task below, add the assertions first, run `run_447 redN --test adaptive_optin` to verify the intended failure, then run `run_447 greenN --test adaptive_optin` after implementing it. Replace N with the task number. Check test counts and failure reasons in the log.

## Task 1 — Make the matrix sensitive to the cause of collection

**Files** — Modify `tests/adaptive_optin.rs`, reuse `tests/common/mod.rs` parsers, create the evidence file above.

- [ ] Add `every_pending_fixture_has_one_row` checking exact directory coverage and duplicate names. Add a negative assertion test that swaps adaptive and hidden counts with the same gate bit. Require the error to name fixture, runtime, mode and counter.
- [ ] Keep `build(name, debug, opt_in)` and `run(bin, debug, collector)`. Replace the single backward flag with `Row::expected(&self, debug: bool, mode: Collector) -> Expected`. Store exact exit and stdout, public build verdict, separate zero/positive adaptive and hidden counts, minimum polls, collections and destroyed arenas, and a per-row outstanding expectation. Share equal values across configurations. Preserve the seven original exit/stdout pairs and zero outstanding.
- [ ] Off must have no GC report. Pending and Eager require a complete report, with `backward_seen` equal to the OR of the two expected backward classes. Prove this OR, do not assume it: the gate opens in `attribute_lease` on the first Backward lease (adaptive or hidden root). Add a fixture with only hidden backward leases (`hidden_backward_leases>0`, `adaptive_backward_leases=0`, gate open); none of the seven Part 1 fixtures has hidden>0, so without it the class separation is dead. No gate implies `is_zero_collector()`. On debug require one complete clean audit, including zero unowned handles, and check both lease classes independently. Require zero outstanding for fully drained cases. For retained cycles do not pin an exact `outstanding` (it is `leases.len()`, which depends on arena grouping and temporary leases): assert a justified range (`>0`, and equal between Off and Pending before the first collection) and record the reasoning. Check normal and debug agree on observable results.
- [ ] Print one evidence row per run including stdout, exit, GC fields and debug counters. Deliberately invert the expected gate for `weak_expired_to_none.bork`, record the failing configuration, restore and rerun. Commit as `test: check adaptive fixture outcomes by collector and lease class (#447)`.

## Task 2 — Pin RFC conversion and adoption controls

**Files** — Add the stems below as `.bork` files in `programs/adaptive_refs_pending/`. Extend `ROWS` and the public build test in `tests/adaptive_optin.rs` here and for each subsequent executable fixture.

- [ ] Split the current unconditional public rejection assertion by row. Adaptive programs must still fail with the existing capability diagnostic. Build and run plain controls without opt-in too.
- [ ] Pair `s34a_holder_keeps_parent` (parent id 1, adaptive Back positive) with `s34c_plain_no_adoption` (0, both backward counters zero). Keep the same holder lifetime. Check the target after parent scope exit in all six runs.
- [ ] Add `none_ref`, `forward_strong_ref` and `structural_ref` with expected results 0, 1 and 1 and no backward leases. Prove the forward counted edge via ordered lease evidence and the structural same-arena read via placement and classification. Exclude accidental hidden roots.
- [ ] Map §3.3 and §3.4(d) to the seven existing fixtures by source operation. Cover live and expired Weak, narrowing, round trip, returned, field and generic conversions. Add `strong_to_ref_extends` with the original Strong cleared, a live read through the new owner, then release and expiry. Check the actual owner ordering for each conversion. Task 4 covers copy, move, store and push.
- [ ] Run the matrix and commit as `test: pair adaptive adoption with plain and forward controls (#447)`.

## Task 3 — Locate collection relative to Weak observations

**Files** — Add pending programs below. Add ordering assertions to `tests/adaptive_optin.rs` using executable MIR and emitted LLVM, following `tests/generated_safepoint.rs`. Share the fixture names and expected latch visits with Part 3.

- [ ] For `s34b_unrooted_cycle` drop both external roots. For `rooted_cycle_abc` construct A → B (Back), B → C and C → A (Strong). Keep only C externally rooted through a collecting poll, traverse all three ids, then drop C. Retain only plain Weak witnesses for the final poll. Verify distinct arenas and no extra counted path.
- [ ] Add `weak_behind_loop_backedge` with no upgrade and `weak_resurrected_then_released` with successful upgrade before the first collecting latch. In the latter, keep only the observation pin across collection, read the id, release the pin before the second collecting latch. Never rebuild the graph in the loop. Assert positive observation pins in debug and verify the pin's lifetime in MIR.
- [ ] For each deliberately retained Off cycle expect live Weak, false IsNone and false equality to None. After proven reclamation in Pending and Eager expect failed binding, true IsNone and equality to None. Compare two Weak witnesses to distinct nodes directly. Expect unequal while live and equal when both expire (§3.5.5). Also pin the mixed case: one live Weak and one None are unequal. Require positive collections and destroyed arenas for collection rows. Do not infer the death of a particular object from totals alone.
- [ ] Add rooted and unrooted `weak_upgrade_in_guard` variants. Assert success while rooted and failure after reclaiming the unrooted graph. Use a bounded loop even in Off. Document observations before and after synchronous polls. Literal concurrent upgrade during collection cannot be expressed.
- [ ] Check the actual CFG path from last root removal to observation, including entry, reset, exit and return polls. Assert Observe before latch poll, pin use after it, ObservationRelease before the next collecting poll, then final Weak checks. Verify LLVM emits the corresponding poll calls. For Eager prove the latch executes with the gate open and no blocking. No per-poll trace exists (the runtime prints only one aggregated `bork gc stats` line at exit), and this plan does not build one. Prove timing without it: Observe/ObservationRelease order against the latch poll in MIR and LLVM, plus `collections`/`arenas_destroyed` growth between phases using one program per phase (as #438 did for the latch). Check both pin-protected and post-release collections separately. Record any unproven timing as blocked and supply the CFG and iteration counts to Part 3 (a per-poll trace would be a separate, justified scope).
- [ ] Run the matrix and commit as `test: prove rooted and unrooted cycle and Weak poll ordering (#447)`.

## Task 4 — Exercise the only counted path through each owner

**Files** — Add pending fixtures below and matrix rows. Use `programs/build/buf/stack_ref_elems_release.bork` as a reference. Inspect `src/codegen/llvm/buf.rs`, `src/codegen/llvm/lower.rs` and `crates/bork_runtime/src/refs.rs` for mutation sites.

- [ ] For each case clear construction temporaries and aliases, collect with the holder intact and print 1 for live. Remove the last edge, cross a collecting poll and print 0 for expiry (1 in Off for a retained cycle). Use an outside Weak witness. Confirm the graph has a Back edge and the holder is the only external counted path.
- [ ] Add `vec_holds_ref_cycle`, `buf_holds_ref_cycle`, `segvec_holds_ref_cycle`. Grow past capacity with a populated slot, verify the old element, overwrite it, verify old target expiry and replacement survival, then release the container. Exercise actual BufGrow and buffer destruction. Force another SegVec segment without assuming relocation.
- [ ] Add `enum_payload_ref_cycle` with copy then move and independent release of the copy, `closure_captures_ref_cycle` with the captured Ref as sole path, and `generic_ref_field` with both generic class and function instantiated. Check generated copy/move and monomorphized bodies.
- [ ] Establish a passing baseline. Independently omit BufGrow source zeroing, ledger relocation, grown-buffer trace registration, adaptive destination classification and overwrite cleanup. Preserve the existing transfer protocol otherwise. Rebuild the affected compiler/runtime for each run. Expect respectively duplicate release, ledger mismatch, lost reachability or trace mismatch, wrong lease class, and retained old target. Record the actual failing row and signal. Restore each edit before the next. A surviving mutation needs a stronger fixture or an explicit unresolved gap.
- [ ] Rerun clean and commit only tests and evidence as `test: exercise adaptive edges across growth and ownership transfers (#447)`.

## Task 5 — Pin publication and independent observation cleanup

**Files** — Extend `tests/adaptive_optin.rs` and pending fixtures. Use a negative test source in the integration test if publication is rejected.

- [ ] Probe `scoped_publication_attempt` with check and opt-in build. For a language rejection assert the specific diagnostic and span. For promotion assert the destination placement in executable MIR and run the published value beyond its original scope. Distinguish a verifier precision failure from a language rejection. Preserve the existing escape rules. Verdicts already recorded in the #443 plan on main apply (among them: scoped publication is promotion P1′, not rejection); Task 5 does not rediscover them.
- [ ] Add `double_observation_cleanup` with nested observations and two independently held observations released in each legal order. Verify both releases by slot in generated MIR, read through the survivor after the first release, and check final expiry after the second. Require at least two pins and no unmatched release or ledger mismatch. Verify O1 cleanup also on early exit.
- [ ] Run the matrix and commit as `test: pin scoped publication and observation cleanup (#447)`.

## Review round 2 clarifications (supersede conflicting text above)

**Weak resurrection and collection timing (Task 3)**
- Aggregate teardown stats do not prove a collection ran while the pin was active. Account for every executed safepoint, including the different cleanup and return paths of phase-prefix fixtures. Prove one real successful collection with the pin active, then another after release. The controlled proof requires `blocked=0`.
- Pending is not EAGER: an active pin or a reached safepoint does not by itself mean pending work exists. Identify the actual E1/E2/E3 event that makes a Pending collection required, and assert on that event.
- Add an emission-level latch-poll mutation (drop or move the latch poll in LLVM emission) and require the timing row to fail. Coordinate exact per-poll counts with #448 (Part 3); do not claim timing from aggregate counters alone.

**Independent observations (Task 5)**
- Spike first: is "release the outer observation while an inner one is still active" expressible in current Bork? Renaming variables does not reverse lifetime order.
- Verify two simultaneously active observation slots, their independent releases and successful survivor access. Historical `observation_pins >= 2` is not enough.
- If a release order is not expressible, document the language limitation and keep the corresponding MIR/runtime coverage. Stop for architectural review only if a required scenario is unexpressible.

**Blocked scenarios and ordering (#447 / #448 / #449)**
- A documented #440 precision blocker is handed forward; the scenario is not marked passed and #447 is not closed prematurely on it. This avoids a deadlock between #447, #448 and #449.
- Separate precision rejection of valid code from implementation or verifier soundness failures. "Production sources unchanged" is an expectation, not a prohibition: a real bug gets an explicit red/green regression and a separately reviewed fix commit. A new soundness gap stops work for architectural review.

**Hidden backward control (Task 1)**
- Spike whether a hidden-only backward lease can be produced naturally by a Bork program. If not, use the existing generated-safepoint ABI harness (`tests/generated_safepoint.rs`) as a separately classified control. Do not change production placement or fabricate adaptive edges.

**Container trace coverage (Task 4)**
- Besides a rooted container preserving a cycle, add a case where the container itself belongs to the unreachable graph. Prove reclamation through correct internal-edge accounting, not through explicit slot clearing and RC teardown. The missing-trace mutation (grown-buffer trace registration) must be killed by this scenario.

**Harness details (Task 1)**
- Reject duplicate GC report fields. Classify blocked fixtures explicitly in `Row`. Isolate temporary binaries per build configuration. Use focused mutation runs, then a complete clean validation.
- Public AdaptiveRef stays gated.

## Completion evidence

- [ ] Run sequentially with the helper. Require exit 0 for each target and inspect the logs.

```bash
run_447 matrix --test adaptive_optin
run_447 gates --test adaptive_publication --test executable_gate --test generated_safepoint --test safepoint_gate --test adaptive_analyses
run_447 lib --lib
for file in tests/*_golden.rs; do
    target=$(basename "$file" .rs)
    run_447 "$target" --test "$target" || break
done
```

- [ ] Record tested SHA, actual commands, exit codes, per-configuration evidence, mutation failures and clean reruns. Check for six observations per executable row and list any blocked cases separately. Verify production sources and public gating remain unchanged. Commit the evidence.
- [ ] For the implementation PR follow AGENTS.md after each push. Verify CI against its current SHA and answer every review thread. Close #447 only after acceptance and green CI with the required scenarios demonstrated.
