# #440 Executable-Gate Precision Implementation Plan (Revision 3)

> **For Hermes:** Use subagent-driven-development skill to implement this plan task-by-task.

**Goal:** Fix the five conservative precision rejections tracked by issue #440 so each named source fixture builds through `verify_executable_with` and emits LLVM, while every invalid program rejected today stays rejected with the same named finding.

**Architecture (revised after the architecture review):** All changes stay inside the lease pass and its call summaries (`src/mir/lease.rs`, `src/mir/lease/storage.rs` and their tests/units); no MIR builder, planner, structural verifier, safepoint placement, codegen, runtime, collector or public language change. Call summaries become SCC-aware bottom-up (`Summaries::of`) and gain a fail-closed, allowlist-based per-callee effect summary (`field_preserving`); a call keeps the caller's field-owner map `fo` only when the callee's whole MIR is proven preserving under an explicit audit table. Object identity becomes a must-fact `oid` established at every object `Alloc` (agreed at joins, cleared for the site on re-allocation), with a written soundness argument and adversarial tests proving it cannot be reconstructed from `pts` or reference operations. **`BufKey::Field` separates two identities**: a conservative **storage alias class** = interned `(monomorphized declaring class of the terminal field, terminal field index)` used by `may_alias`/`key_dead`/`relocate`, and an exact **full field-path id** (+ base local) used only for exact bookkeeping (`revived`, `forget`, place identity). This distinguishes `H.scratch` from `Child.buf` (case 5) and `H.buf` from `Other.buf` (case 4) without ever treating different access paths to the same terminal field as disjoint.

**Tech Stack:** Rust compiler `bork` (`cargo test --features codegen`), LLVM 23 environment from `AGENTS.md`, integration fixtures in `tests/executable_gate.rs`, new emission/CLI harness `tests/executable_gate_emission.rs`, unit/state tests in `src/mir/lease*.rs`.

**Issue:** <https://github.com/andrzejwitkowski/Bork/issues/440> (follow-up of #434 / PR #439; readiness record `docs/superpowers/plans/2026-12-14-449-evidence.md`; parent #426 / #391)

**Base:** `origin/main` at `45f2a9182efc00360bdab4a1fe8b61da990c0837` (checked 2026-12-14; includes #450 public activation). The main checkout `/home/enrju/projects/Bork` is on `feat/418-p3-followup` with uncommitted/untracked edits — **do not build or edit there**. Create a fresh worktree:

```bash
git -C ~/projects/Bork fetch -q origin
git -C ~/projects/Bork worktree add ~/projects/Bork-440 -b feat/440-executable-gate-precision origin/main
mkdir -p ~/projects/Bork-440/docs/superpowers/plans
cp ~/projects/Bork/docs/superpowers/plans/2026-12-14-440-executable-gate-precision.md ~/projects/Bork-440/docs/superpowers/plans/
cd ~/projects/Bork-440
```

Line numbers are on that base SHA and will move as tasks land.

## Revision 2 — architecture review response (2026-12-14)

Reviewer claims verified against base `45f2a91`; none adopted unverified:

- **P1 nested aliasing (confirmed in code):** `storage.rs:163-176`/`:218-224` aliases `Field` by its second component; class-value locals are copyable and `c.buf`, `h.child.buf`, `h.other.buf` can reach the same terminal field storage. **Fix:** Task 4 separates conservative storage alias class `(terminal declaring monomorphized class, field index)` from exact `(base, full path)` bookkeeping; new negative controls (direct vs nested, `h.child` vs `h.other`, holder alias/replacement, unknown projections/storage) at real-MIR/state/model level; M-5-2 replaced.
- **P1 call effects (confirmed in code):** v1 blacklist missed `Intrinsic` with bare dst (`SlotStore`/`SlotDrop`/`SlotTake`, `BufGrow`/`SegGrow`) and `Rvalue::Closure` (`body.rs:168-204`, `walk :519-528`); mutable borrow/destruction unaudited; purity unit test `main` did not call `relay` (unreachable bodies after monomorphization). **Fix:** Task 2 exhaustive fail-closed allowlist with per-operation audit, argument-reachable write negative, fresh-object write policy negative, reachable purity unit body assertions.
- **P2 identity (gap confirmed):** v1 lacked soundness argument, adversarial tests, and separation from `f`/`pv`. **Fix:** Task 3 invariant/proof, state/MIR/source adversarial tests, reconstruction checks through `pts`/`Create`/`Clone`/`Rehome`/`Observe`, join/conditional/nested-loop tests, separate-field assertions.
- **P2 summaries (confirmed):** v1 used linear position lookup and recursive Tarjan. **Fix:** Task 1 name→index map + iterative Kosaraju, callee-first order pinned by test; tests for argument permutation, multiple wrappers, mixed proven/unknown returns, conflicting parameter owners.
- **P2 mutation validity (confirmed):** recursive SCCs skip `buf_summary`, so M-1-2 could not be killed by recursive callees; v1 `M-2-1` was contradictory; IDs collided. **Fix:** Task 7 unique catalog (`C1-…`..`C5-…`, `H-439-1..16`); C3-M2/M3 use acyclic multi-return bodies; every mutant compiles and kills its named assertion; recursive tests remain negatives only.
- **P2 validation (gap confirmed):** v1 made the 198-config matrix optional and had no per-case emission evidence. **Fix:** Task 6 emission/CLI harness for every positive/negative; Task 7 matrix mandatory via `BORK_ADAPTIVE_MATRIX_REPORT`, full workspace with/without codegen, all golden targets without `BORK_BLESS`, legacy equivalence, timing/mutation suites.
- **Scope:** no runtime/collector/planner/MIR builder/codegen/public change, no future AdaptiveRef-to-Weak optimization, #426 stays open.

## Revision 3 — second architecture review response (2026-12-14)

Narrow revision after checking the review against Revision 2 and the base code (only Tasks 2, 4, 5, mutation catalog, acceptance map and Not claimed change):

- **P1 revival semantics (confirmed):** Revision 2 gave `revived.contains(k)` unconditional precedence over explicit `dead` alias-class marks and permitted nested exact-path revival; a holder/prefix change (`h.child = B`) without redefining `h`, alias-mediated writes and calls left `revived` stale. **Fix:** explicit `dead` marks always win; `revived` only shields `any_field_dead`, only for single-step places (`BufKey::Field { nested: false }`); `Ctx::revive_key` refuses nested places; nested revival is deferred outside #440; `revived` is invalidated on projected writes/`CopyInto`/`Promote`, local redefinitions/consumes, non-preserving/closure calls and relocations. Transfer-level tests cover prefix replacement, alias-mediated replacement, call-mediated replacement and CFG joins. Case 5 uses terminal-field disjointness only.
- **P2 effect classification completeness:** `operand_preserves` audits every `Operand`, including `Use::Op(Operand::Move(p))` in `RefOp`/`Intrinsic` operands; the belt also rejects `Op(Move(non-bare))`; all intrinsic args are checked; `TermKind::Call` requires `dest.is_bare()` and all args preserve independently of the callee summary; added a reachable callee that overwrites the class-valued field (`x.child = Child()`) used by the caller's Conf proof; callee-only fixtures call the helper from `main` so the monomorphized body is verified (not a vacuous main).
- **P2 storage model:** `storage_model.rs` `field_key` uses alias class = field index (`class: f`), preserving distinct fields; `FIELD`/`FIELD2` are different alias classes; direct `may_alias` laws and a transfer-level local-buffer alias test added.
- **P2 mutation validity:** C3-M2 fixture returns `h.fresh(2)` vs `bufEmpty()` and adds a unit assertion that `buf_leaves` is false and `run` findings are empty (so the all-return ownership check decides); C4-M4 gets the direct `may_alias` laws and transfer alias test; new C4-M6 (stale revival across prefix/holder/alias/call) and C4-M7 (revived precedence / nested revival) mutants; all historical `H-439-1..16` retained.
- **Accepted without redesign:** iterative Kosaraju + callee-first order, transitive argument-index summaries, newest-instance `oid`, separation of exact paths from terminal alias classes, mandatory public matrix/legacy/goldens/workspace validation, production verifier + LLVM emission + CLI evidence.

## Global Constraints

- **Scope is verifier precision only.** No change to `src/mir/build/**`, `src/mir/plan.rs`, `src/mir/verify.rs` structural rules, `src/mir/safepoint.rs`, `src/codegen/**`, `crates/bork_runtime/**`, collector, `RetOrigin`, or public language/capabilities. No AdaptiveRef-to-Weak optimization here. `verify_executable_with` stays on at emission (`src/codegen/llvm/mod.rs:82`) and in `--emit-mir` (`src/mir/emit.rs:19`). No fixture under `programs/`, no prelude, no golden change; golden snapshots are never re-blessed in this work.
- **Acceptance is per fixture, with production evidence.** Every case: (a) source acceptance fixture flips `assert_rejected`→`assert_clean`; (b) paired negative control differs in exactly the load-bearing property and stays rejected with the named finding; (c) production executable path (`build_program` → `verify_executable_with` → `emit_module_from` → public `bork build`) is exercised in Task 6 for every repaired positive and every new negative; (d) unit/state/MIR evidence where source cannot express the alias/identity shape; (e) escaped mutations with observed killer. Evidence class is labelled explicitly: `LL` (language-level source), `EMIT` (production MIR + verifier + LLVM emission/CLI), `MIR` (well-typed executable MIR edited/constructed directly), `STATE`/`MODEL` (Ctx/Bufs/storage model), `MUT`.
- **No vacuous passes.** Every test asserts a specific outcome and on the base branch fails for the intended reason. Negative controls whose helper body is itself rejected must be rejected-as-unrelated and discarded: prove `findings(callee-only program) == []` first. Unit tests over `Summaries::of` must assert the analysed bodies actually exist after monomorphization (reachable from `main`) before asserting `no_field_writes`/summary absence.
- **Mutations as evidence (unique IDs).** Task 7 catalog is the single source of IDs: `H-439-1..16` (all 16 historical #439 mutations, aliased where the same edit is now a new ID), `C1-…` (case 1), `C2-…` (case 2), `C3-…` (case 3), `C4-…` (case 4), `C5-…` (case 5). Each mutant: compiles, fails the exact intended assertion (record test name + failing line/message), reverted before commit. A mutant killed by a compile error, parse failure or unrelated assertion is invalid and must be replaced. Recursive-callee tests are ordinary negatives, not claimed as mutation killers (C3-M2/M3 use acyclic bodies).
- **Test-change register (strict).** The only pre-existing tests whose verdicts change are the ones asserting a removed #440 limitation: `tests/executable_gate.rs::{a_call_drops_every_field_owner_fact, a_site_that_allocates_more_than_once_has_no_object_identity, a_summary_is_not_transitive}` (renamed/flipped, mapping in PR body); `src/mir/lease/buf_tests.rs::{a_summary_names_the_argument_whose_arena_holds_the_buffer_and_is_never_transitive, a_buffer_reached_through_a_nested_projection_is_dead_when_any_field_may_be}` (flipped/recast); plus mechanical `BufKey::Field` constructor updates, `Ctx { .. }` literal fields, and the `tests/common` fixture extraction. Any other pre-existing negative verdict change is **stop-and-investigate**, never a re-baseline. `tests/programs.rs` legacy strict equivalence and every golden must remain unchanged.
- **Revival policy (Revision 3).** Explicit relocation `dead` alias-class marks always override `revived`. `revived` is exact single-step-only (`nested: false`), shields only `any_field_dead`, and is invalidated on projected field writes/`CopyInto`/`Promote`, any local def/consume, non-preserving/closure calls and relocations. Nested-path revival requires object-sensitive holder-stability analysis and is outside #440.
- **Case 2 interpretation flagged.** The issue says “allocated since the loop header, within this iteration”. Implemented as the closest sound abstract property: must-fact `oid[l] = site` set at `Alloc`, agreed at joins, cleared for every local when the site allocates again; `pts`-singleton fallback keeps its `repeated` guard. The soundness proof and adversarial tests are in Task 3. If the owner wants an explicit loop-header token, revise Task 3 before implementation.
- **Tests throttled per `AGENTS.md`.** Export `LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu` and `LLVM_SYS_231_PREFIX=/home/enrju/llvm23-prefix/usr/lib/llvm-23`; run `nice -n 19 cargo test -j1 --features codegen <target> -- --test-threads=1 > /tmp/b440-<step>.log 2>&1`; never `BORK_BLESS`. Narrow targets first; whole workspace validation is mandatory in Task 7 (run as sequential logged commands; the AGENTS warning about parallel LLVM/process memory applies).
- **GitHub writes only after the owner's go-ahead.** Draft PR references #440; closing #440 requires owner acceptance of evidence; #426 stays open for its unrelated items (2)-(4); no agent-initiated issue comments/ticks/closes. Do not implement future general AdaptiveRef-to-Weak optimization in #440.

## Site inventory (recorded on base 45f2a91)

- `src/mir/lease.rs:102` `BufKey { Site(u32), Field(Local, u32) }`; `S` `oid :291-292`, `fv :295`, `fo :296-299`, `alloc_seen :302`, `repeated :303`; join `:428-441`.
- `src/mir/lease.rs:482-526` `Summaries { buf }`, `Summaries::of` (non-transitive `&none`), `buf_summary`; `:528` `make_ctx`, `:557` `run`; test `Ctx { .. }` literals `:2775`, `:2859`.
- `src/mir/lease.rs:891-895` `field_key`; call sites `Self::field_key` `:1939, :1985, :2003, :2010, :2286, :2640, :2664`. `:962-965` `site_of`; `:996` `fo_write`; `:1015` `fo_transfer` (`repeated :1021-1023`); `:1057` `returned_buf_owner`; `:1071` `buf_leaves`; `:1089` `call_buf_owner`.
- `src/mir/lease.rs:1276` `block` (`st.fo.clear()` `:1295-1298`); call result buffer key `:1326-1334`; `ref_op` `:2542-2610` (`Create` oid `:2550`, `Clone` `:2581`, `Rehome` `:2594`); `is_dead :1935`; `publish :1979`; `copy :1993` (`g.oid :2021`, `g.fv :2023`); `stmt :2048` (`fo_next :2051/:2293`, `Alloc` state `:2306-2318`, `gens` `:2383-2409`, `StmtKind::Alloc` arm `:2069-2074`); tests `:2789-2884`.
- `src/mir/lease/storage.rs:72-126` `Store`/`Fact`/`Bufs`; `may_alias :163-176`; `forget :201-216`; `key_dead :218-224`; `name_dead`/`some_field_dead :234-243`; `single_fresh`/`publishable :256-272`; `join :274-300`; `allocate :303`; `loaded :338`; `publish :346`; `source_of :366`; `relocate :378-421`; `revive :424-431`.
- `src/mir/lease/storage_laws.rs` (`FIELD`/`FIELD2 :9-10`, alias `:160-180`, invariants `:334,:367`, field tests `:465-543`); `storage_model.rs` (`field_key :213`, `check_fields :378`); `buf_tests.rs` (`program_bodies :11`, summary `:145-163`, nested `:823-844`, synthetic keys `:132,:226,:334,:351,:489-493,:766,:796-843,:875-882`).
- `src/mir/body.rs` `Operand :111-117`, `Rvalue :152-165`, `IntrinsicOp :168-204`, `RefOp :207-221`, `StmtKind :224-247`, `TermKind :293-324`, `walk :428-557` (`Intrinsic` `Use::Def(dst)` `:526-528`).
- `tests/executable_gate.rs` helpers `:11-35`; cases 1-3 `:108-112`, `:114-119`, `:163-167`; negatives `:149-160,:170-172,:175-179,:186-198`; `buf_program :138`, `unsafe_method :207`.
- `tests/adaptive_refs.rs` matrix `:392-430` (`seen.len() == 198 :417`, report env `:418-430`); rows `:373`; CLI build `:470`. `tests/programs.rs:516-528` legacy equivalence (`tests/legacy_build_corpus.txt`).
- Golden targets: `arena_report_golden`, `hir_adaptive_refs_golden`, `hir_types_golden`, `hover_golden`, `memory_plan_golden`, `mir_golden`, `mir_layout_golden`, `mono_instances_golden`. `tests/common/mod.rs` shared utilities; `tests/adaptive_shapes.rs:1-45` emission+CLI pattern; `tests/adaptive_mutations.rs:62-75` clean-vs-mutant emission pattern.

## Acceptance map (target)

| # | Issue case | LL acceptance fixture (`tests/executable_gate.rs`) | Paired negatives (must stay rejected; named finding) | MIR/state/model evidence | Emission evidence (`tests/executable_gate_emission.rs`) | Mutations |
|---|---|---|---|---|---|---|
| 1 | Call drops every `fo` fact | `a_call_that_writes_no_class_field_keeps_every_field_owner_fact` (was `a_call_drops_every_field_owner_fact`), `assert_clean` | `a_call_that_writes_a_field_of_an_object_reachable_from_its_argument_drops_every_field_owner_fact`; `a_call_that_replaces_the_class_valued_field_used_by_the_conf_proof_drops_the_field_owner_fact` (`x.child = Child()` through arg; reachable callee-only fixture); `a_call_that_writes_a_field_of_a_fresh_object_drops_every_field_owner_fact` (separate conservative-policy test); `a_call_through_a_wrapper_that_writes_a_field_drops_every_field_owner_fact` — all `Conf: Create` | purity units with reachable bodies (main calls helpers): `the_effect_summary_marks_only_field_preserving_callees`; `operand_preserves`/call-dest audit (Task 2) | positive: production verify empty + `emit_module_from` Ok + CLI build Ok; negatives: `Conf: Create` finding + emit Err `invalid MIR` + CLI build fails | C1-M1..M4 |
| 2 | Repeated loop site has no object identity | `a_site_allocated_in_a_loop_keeps_the_object_identity_of_this_iteration` (was `a_site_that_allocates_more_than_once_has_no_object_identity`), `assert_clean` | `an_object_used_after_the_loop_has_no_iteration_identity` (LL if expressible, else MIR-level with same finding); `a_conditional_reallocation_drops_the_identity_at_the_join`; `an_identity_from_an_inner_loop_does_not_escape` (MIR/STATE) — `Conf: Create` | `lease.rs`/`buf_tests`: newest instance clears old locals/copies; Create/Clone/Rehome/Observe propagation cleared; `site_of` pts fallback blocked by `repeated`; join agrees; oid does not touch `f`/`pv`/`refs` | positive: verify empty + emit Ok + CLI; negatives (LL/MIR): named finding + emit Err `invalid MIR` | C2-M1..M5 |
| 3 | Summaries not transitive | `a_summary_through_a_wrapper_is_transitive` (was `a_summary_is_not_transitive`), `assert_clean` | `a_recursive_callee_has_no_summary`, `mutually_recursive_callees_have_no_summary`, `a_multi_return_body_with_one_unproven_return_has_no_summary`, `a_multi_return_body_with_different_parameter_owners_has_no_summary`, `a_buffer_handed_to_another_function_before_it_is_returned_has_no_summary` (`NO_OWNER`) | `buf_tests`: wrapper flipped; 3-level chain callee-first; argument permutation (index 1); mixed/conflicting return owners; reversed body order; duplicate-name unchanged | positive: verify empty + emit Ok + CLI; wrapper negatives: NO_OWNER + emit Err `invalid MIR` | C3-M1..M4 |
| 4 | Same-index fields of unrelated classes share a mark | `a_grown_field_of_one_class_does_not_consume_a_same_index_field_of_another_class` (`assert_clean`, `H.run(other: Other)` → `this.take(other.buf)`); read variant `a_same_index_field_of_another_class_can_be_read_after_a_grow` | `a_grown_field_of_the_same_class_still_rejects_a_same_index_field_through_an_alias` (`other: H`, `h.run(h)`; T1 `is passed to a call but names a buffer whose storage may have been relocated`); alias-class negatives in Task 4 (direct vs nested, different nested paths, local alias, holder replacement, unknown projections/storage) | `buf_tests` real parsed MIR places: alias class equals across paths/base; path ids differ; transfer-level revival/prefix/alias/call/join tests; `storage_laws` direct `may_alias`/alias-class/revive laws; model class=f preserves fields | positives: verify empty + emit Ok + CLI; same-class negative: named T1 finding + emit Err `invalid MIR` + CLI fails | C4-M1..M7 |
| 5 | Nested projection dead when any field is | `a_nested_field_projection_is_not_dead_when_only_an_unrelated_field_was_relocated` (`assert_clean`, `this.child.buf.cap()` after growing `this.scratch` via local) | direct-vs-nested alias control (`c.buf` vs `this.child.buf` same alias class ⇒ dead together, MIR/STATE); `h.child.buf` vs `h.other.buf`; holder replacement; no-path fallback (`some_field_dead`) still dead; source nested-grow negative not claimed (Not claimed) | `buf_tests` real places: path identity distinct for two prefixes ending same terminal class/index; alias class same for direct vs nested; nested `revive_key` None and never revived; fallback for enum/array/`Some` | positive: verify empty + emit Ok + CLI; fallback/alias negatives as MIR/STATE; emit checked where LL/MIR executable | C5-M1..M5 |

## Task 0: Worktree, baseline, prerequisite record (no compiler change)

**Files:** add this plan file only.

- [ ] **Step 1:** Create the worktree exactly as in **Base**; `git rev-parse HEAD` → `45f2a9182efc00360bdab4a1fe8b61da990c0837` (or newer main; record SHA).
- [ ] **Step 2:** Record issue states:
  `for n in 440 426 391 449 443 450 452 448 447 434; do gh issue view $n --repo andrzejwitkowski/Bork --json number,state,title --jq '"\(.number) \(.state) \(.title)"'; done`
  Expected plan time: #440/#426/#391 OPEN; #449/#443/#450/#452/#448/#447/#434 CLOSED. Record; #440 remains the open follow-up; #426 stays open for unrelated items.
- [ ] **Step 3:** Environment: `env | grep -c BORK_EXPERIMENTAL_ADAPTIVE_REF` → 0; `test -d ~/llvm23-prefix/usr/lib/llvm-23`; `clang --version`.
- [ ] **Step 4 (baseline, record exits/counts):**
  ```bash
  export LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu
  export LLVM_SYS_231_PREFIX=/home/enrju/llvm23-prefix/usr/lib/llvm-23
  nice -n 19 cargo test -j1 --features codegen --test executable_gate -- --test-threads=1 > /tmp/b440-baseline-gate.log 2>&1; echo "gate=$?"
  nice -n 19 cargo test -j1 --features codegen --lib mir::lease -- --test-threads=1 > /tmp/b440-baseline-lease.log 2>&1; echo "lease=$?"
  ```
  Expected: `executable_gate` 27 passed; `mir::lease` filter 62 passed (`buf_tests` 37 + lease tests 10 + storage_laws 12 + storage_model 3; record actual). The five #440 fixtures are currently rejected as recorded in `2026-12-14-449-evidence.md`.
- [ ] **Step 5:** `git add docs/superpowers/plans/2026-12-14-440-executable-gate-precision.md && git commit -m "docs: #440 executable-gate precision plan (revision 2)"`.

## Task 1: Case 3 — bottom-up SCC-aware buffer summaries (iterative, call-graph map)

**Objective:** A callee that returns another callee's buffer gets a summary naming the argument of *this* body whose arena owns it; recursive SCCs and duplicate names stay unknown; summaries are computed callees-first using an iterative graph traversal.

**Files:**
- Modify: `src/mir/lease.rs` (`Summaries` :482-503, `buf_summary` :505-526; add helpers near it)
- Modify: `tests/executable_gate.rs` (test :163-167 + new tests)
- Modify: `tests/common/gate_fixtures.rs` (created in Task 6/0 fixture extraction) and `tests/executable_gate_emission.rs`

**Step 1: RED tests.** Replace `a_summary_is_not_transitive` (:163-167) with:

```rust
#[test]
fn a_summary_through_a_wrapper_is_transitive() {
    // #440 case 3 (was `a_summary_is_not_transitive`): `wrap` returns the buffer `H.fresh` allocated in `h`'s arena.
    assert_clean(&gate_fixtures::case3_wrapper());
}
```

Add to `tests/executable_gate.rs`:

```rust
#[test]
fn mutually_recursive_callees_have_no_summary() {
    assert_rejected(&gate_fixtures::case3_mutual_recursion(), NO_OWNER);
}

#[test]
fn a_multi_return_body_with_one_unproven_return_has_no_summary() {
    // Acyclic: one return proven (own fresh allocation), the other returns a field buffer (unknown owner).
    assert_rejected(&gate_fixtures::case3_mixed_returns(), NO_OWNER);
}

#[test]
fn a_multi_return_body_with_different_parameter_owners_has_no_summary() {
    // Acyclic: both returns proven but owned by different parameter arenas (a vs b).
    assert_rejected(&gate_fixtures::case3_conflicting_owners(), NO_OWNER);
}
```

Fixtures in `tests/common/gate_fixtures.rs` (built on `BUF_HEAD`-style H plus `held: Buf<i32>` where needed):

```rust
pub fn case3_wrapper() -> String { /* H fresh + `unsafe fun wrap(h: H): Buf<i32> { return h.fresh(2) }`; `S(wrap(h), 0)` */ }
pub fn case3_mutual_recursion() -> String { /* even/odd calling each other, base case h.fresh(2)/h.fresh(3); `S(even(h, 2), 0)` */ }
pub fn case3_mixed_returns() -> String {
    // class H { n: i32\n held: Buf<i32>\n unsafe fun fresh(cap: i32): Buf<i32> { return bufAlloc::<i32>(arenaOf(this), cap) } }
    // unsafe fun maybe(h: H, n: i32): Buf<i32> { if (n > 0) { return h.fresh(2) }\n    return bufEmpty::<i32>() }
    // main: val h = H(0, bufEmpty::<i32>()); val s = S(maybe(h, 1), 0)
}
pub fn case3_conflicting_owners() -> String {
    // unsafe fun pick(a: H, b: H, flag: bool): Buf<i32> { if flag { return a.fresh(1) }\n    return b.fresh(2) }
    // main: val h = H(0, bufEmpty::<i32>()); val k = H(0, bufEmpty::<i32>()); val s = S(pick(h, k, true), 0)
}
```

In `src/mir/lease/buf_tests.rs` replace `a_summary_names_the_argument_whose_arena_holds_the_buffer_and_is_never_transitive` (:144-163) with unit coverage of transitivity, order, argument permutation and callee-first order:

```rust
#[test]
fn summaries_bottom_out_through_multiple_wrappers_and_permuted_arguments() {
    // Bodies: H.fresh (arg0 = receiver), wrap(h) -> h.fresh(2) (arg0), wrap1(k, h) -> h.fresh(k) (arg1),
    // chain(h, extra) -> wrap1(extra, h) (arg0, forwarded through inner index 1), maybe/pick as in the LL fixtures.
    let (tcx, bodies) = program_bodies(MULTI_WRAP);
    let names: Vec<&str> = bodies.iter().map(|b| b.name.as_str()).collect();
    for want in ["H.fresh", "wrap", "wrap1", "chain", "maybe", "pick", "main"] {
        assert!(names.contains(&want), "fixture body {want} unreachable after monomorphization: {names:?}");
    }
    let sums = Summaries::of(&bodies, &tcx);
    let named: BTreeMap<&str, usize> = sums.buf.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    assert_eq!(named.get("H.fresh"), Some(&0));
    assert_eq!(named.get("wrap"), Some(&0));
    assert_eq!(named.get("wrap1"), Some(&1), "h is argument index 1 in wrap1(k, h)");
    assert_eq!(named.get("chain"), Some(&0), "forwarded through inner index 1 to chain's arg 0 (h)");
    assert!(!named.contains_key("maybe"), "mixed proven/unknown returns get no summary");
    assert!(!named.contains_key("pick"), "two proven returns with different parameter owners get no summary");
    let mut reversed = bodies.clone();
    reversed.reverse();
    let rev = Summaries::of(&reversed, &tcx);
    assert_eq!(rev.buf, sums.buf, "body order must not change summaries");
}
```

Add `the_mixed_return_fixture_reaches_the_all_return_ownership_check_not_buf_leaves` in `buf_tests`: parse the `maybe` body from the mixed fixture, assert `!make_ctx(&body, &tcx, None, &Summaries::default()).buf_leaves(body)` and `run(&body, &tcx, None, &Summaries::default()).0.is_empty()`, then `buf_summary(&body, &tcx, &Summaries::default()).is_none()`; do the same `buf_leaves == false` check for `pick` (conflicting owners). This proves C3-M2/M3 reach the all-return ownership check rather than an earlier `buf_leaves`/findings rejection.

Keep `a_recursive_callee_has_no_summary` and `a_name_that_two_bodies_share_gets_no_summary` unchanged; add `a_three_level_wrapper_chain_summarises_callees_first` in `buf_tests` (uses `MULTI_WRAP` or a minimal 3-level chain) asserting `chain` gets a summary (processing callers before callees would yield none).

**Step 2: Run RED.**

```bash
nice -n 19 cargo test -j1 --features codegen --test executable_gate a_summary_through_a_wrapper_is_transitive -- --test-threads=1
nice -n 19 cargo test -j1 --features codegen --test executable_gate a_multi_return_body_with_one_unproven_return_has_no_summary -- --test-threads=1
nice -n 19 cargo test -j1 --features codegen --test executable_gate a_multi_return_body_with_different_parameter_owners_has_no_summary -- --test-threads=1
nice -n 19 cargo test -j1 --features codegen --lib summaries_bottom_out_through_multiple_wrappers_and_permuted_arguments -- --test-threads=1
```

Expected: first and fourth FAIL (no `wrap`/`chain` summary on base), multi-return tests PASS on base (already rejected) and the unit test's reachability assertions PASS; if `MULTI_WRAP` fails to build or bodies are missing, fix fixture syntax/reachability only, never weaken assertions.

**Step 3: Implement iterative SCC bottom-up (GREEN).** In `src/mir/lease.rs` add:

```rust
/// Named `Call` callees (`CallClosure` is unknown, not a graph edge).
fn calls_in_body(body: &Body) -> Vec<&str> {
    body.blocks.iter().filter_map(|b| b.term.as_ref()).filter_map(|t| match &t.kind {
        TermKind::Call { callee, .. } => Some(callee.as_str()),
        _ => None,
    }).collect()
}

/// SCCs of the unique-name call graph, callees before callers, iterative only (no compiler-stack recursion).
/// Build `names`, a `BTreeMap<&str, usize>` name->index map, adjacency `adj` and reverse `radj` from
/// `calls_in_body` filtered by that map; run iterative DFS finish order on `adj` (explicit `(node, next_edge)` stack),
/// then iterative Kosaraju on `radj` in reverse finish order; reverse the collected components so callees come first.
/// The unit test `a_three_level_wrapper_chain_summarises_callees_first` pins the order.
fn callee_first_sccs(unique: &BTreeMap<&str, &Body>) -> Vec<Vec<String>> { /* implement iterative Kosaraju as specified; keep only explicit stacks, no `fn go` recursion */ }

impl Summaries {
    pub fn of<'a>(bodies: impl IntoIterator<Item = &'a Body>, tcx: &TyCtx) -> Summaries {
        let bodies: Vec<&Body> = bodies.into_iter().collect();
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for b in &bodies {
            *counts.entry(b.name.as_str()).or_default() += 1;
        }
        let unique: BTreeMap<&str, &Body> = bodies.iter().filter(|b| counts[b.name.as_str()] == 1).map(|b| (b.name.as_str(), *b)).collect();
        let mut sums = Summaries::default();
        for scc in callee_first_sccs(&unique) {
            let single = scc.len() == 1 && !calls_in_body(unique[scc[0].as_str()]).contains(&scc[0].as_str());
            if !single {
                continue; // recursion is unknown
            }
            let name = scc[0].as_str();
            if let Some(i) = buf_summary(unique[name], tcx, &sums) {
                sums.buf.insert(name.to_string(), i);
            }
        }
        sums
    }
}
```

`buf_summary` is unchanged: it rejects any body the verifier finds non-empty, requires every `Return` to prove the same owner parameter, and rejects buffers that leave (`buf_leaves`).

**Step 4: Run GREEN + regressions.**

```bash
nice -n 19 cargo test -j1 --features codegen --test executable_gate -- --test-threads=1 > /tmp/b440-t1-gate.log 2>&1; echo "gate=$?"
nice -n 19 cargo test -j1 --features codegen --lib mir::lease -- --test-threads=1 > /tmp/b440-t1-lease.log 2>&1; echo "lease=$?"
```

Expected PASS; only the summary flip/new tests changed; `a_recursive_callee_has_no_summary`, `a_buffer_handed_to_another_function...`, `a_name_that_two_bodies_share_gets_no_summary` unchanged.

**Step 5: Mutations (revert each; record exact failing assertion).**
- C3-M1 (also H-439-7): `buf_summary(unique[name], tcx, &Summaries::default())` → `a_summary_through_a_wrapper_is_transitive` fails (`NO_OWNER`).
- C3-M2: in `buf_summary` replace `let owner = rets.values().copied().collect::<Option<Vec<Local>>>()?;` with `let owner = rets.values().flatten().next().copied()?;` → `a_multi_return_body_with_one_unproven_return_has_no_summary` is accepted (fails), provided `the_mixed_return_fixture_reaches_the_all_return_ownership_check_not_buf_leaves` confirms the fixture is not rejected earlier. Not claimed on recursive tests.
- C3-M3: replace the all-equal owner check (`owner.iter().any(|o| *o != first)`) with accept-first (`let first = *rets.values().flatten().next()?; ... Some(first)`) → `a_multi_return_body_with_different_parameter_owners_has_no_summary` fails.
- C3-M4: reverse `comps` back (process sources before callees) → `summaries_bottom_out_through_multiple_wrappers_and_permuted_arguments` / three-level chain fails (outer summaries absent).

**Step 6: Commit** `fix: executable-gate precision case 3 — transitive buffer summaries (#440)`.

## Task 2: Case 1 — fail-closed call effect summary keeps field-owner facts

**Objective:** A call keeps the caller's `fo` map only when the callee's entire MIR is proven field-preserving under an exhaustive whitelist + per-operand audit; any effectful or unclassified operation, projected move/destination, closure call, unknown/duplicate/recursive callee drops `fo` as today.

**Files:**
- Modify: `src/mir/lease.rs` (`Summaries`/`impl` :482-503; add classifier helpers; `Summaries::of` loop; `block` :1295-1298)
- Modify: `tests/executable_gate.rs` (:108-112 flip + new negatives + `body_names` helper)
- Modify: `src/mir/lease/buf_tests.rs` (purity unit + classifier operand/dest unit with reachable bodies)
- Modify: `tests/common/gate_fixtures.rs`, `tests/executable_gate_emission.rs`

**Step 1: RED tests + paired controls.** Flip the case 1 test (:108-112) via `gate_fixtures::case1_pure_call()`:

```rust
#[test]
fn a_call_that_writes_no_class_field_keeps_every_field_owner_fact() {
    // #440 case 1 (was `a_call_drops_every_field_owner_fact`): empty `touch` proves no class-field write.
    assert!(gate_fixtures::body_names(&gate_fixtures::case1_pure_call()).iter().any(|n| n == "touch"), "helper body must be reachable/verified");
    assert_clean(&gate_fixtures::case1_pure_call());
}
```

Add the four paired negatives. Every callee-only fixture has a `main` that **actually calls** the helper (so monomorphization emits and `findings` verifies the helper body — a main that returns immediately would be vacuous):

```rust
#[test]
fn a_call_that_writes_a_field_of_an_object_reachable_from_its_argument_drops_every_field_owner_fact() {
    // Policy negative: callee mutates a caller-reachable Parent i32 field (`x.n = 1`) through its argument.
    let callee = gate_fixtures::case1_argument_write_callee_only();
    assert!(gate_fixtures::body_names(&callee).iter().any(|n| n == "touch"), "helper body reachable");
    assert_clean(&callee);
    assert_rejected(&gate_fixtures::case1_argument_write(), "Conf: Create");
}

#[test]
fn a_call_that_replaces_the_class_valued_field_used_by_the_conf_proof_drops_the_field_owner_fact() {
    // Actual field-owner invalidation: callee overwrites the class-valued `child` field used by the caller's Conf proof.
    let callee = gate_fixtures::case1_argument_write_child_callee_only();
    assert!(gate_fixtures::body_names(&callee).iter().any(|n| n == "touch"), "helper body reachable");
    assert_clean(&callee);
    assert_rejected(&gate_fixtures::case1_argument_write_child(), "Conf: Create");
}

#[test]
fn a_call_that_writes_a_field_of_a_fresh_object_drops_every_field_owner_fact() {
    // Policy negative (conservative per-callee summary): the callee writes a field of a fresh Box it allocates itself.
    let callee = gate_fixtures::case1_fresh_write_callee_only();
    assert!(gate_fixtures::body_names(&callee).iter().any(|n| n == "touch"), "helper body reachable");
    assert_clean(&callee);
    assert_rejected(&gate_fixtures::case1_fresh_write(), "Conf: Create");
}

#[test]
fn a_call_through_a_wrapper_that_writes_a_field_drops_every_field_owner_fact() {
    // `relay` has no local write; it is not preserving only because its callee `touch` writes through the argument.
    assert_clean(&gate_fixtures::case1_argument_write_callee_only());
    assert_rejected(&gate_fixtures::case1_wrapper_argument_write(), "Conf: Create");
}
```

Fixtures (`tests/common/gate_fixtures.rs`; add `pub fn body_names(src: &str) -> Vec<String>` there using `check_allowing_unsafe` + `monomorphize` + `build_program` so reachability is asserted):
- `NESTED` base: `class Node { value: i32 } / class Child { next: ArenaRef<Node> } / class Parent { child: Child }`.
- `case1_pure_call`: `NESTED` + `fun touch(p: ArenaRef<Parent>) { }` + `touch(parent)` before the `if val (a = parent, b = parent)`.
- `MAX_PARENT`: `class Parent { child: Child\n    n: i32 }` constructed as `Parent(Child(), 0)`. `case1_argument_write_callee_only`: classes + `fun touch(p: ArenaRef<Parent>) { if val (x = p) { x.n = 1 } }` + `fun main(): i32 { val p: ArenaRef<Parent> = Parent(Child(), 0)\n    touch(p)\n    return 0 }`; assert verifier clean (helper reached). `case1_argument_write`: `MAX_PARENT` + `touch(parent)` before the `if val...` block with `a.child.next = node`.
- `case1_argument_write_child_callee_only`: `NESTED` classes + `fun touch(p: ArenaRef<Parent>) { if val (x = p) { x.child = Child() } }` + `fun main(): i32 { val p: ArenaRef<Parent> = Parent(Child())\n    touch(p)\n    return 0 }`; assert clean and helper reached. `case1_argument_write_child`: `NESTED` + same `touch` + `touch(parent)` before the observed `if val (a = parent, b = parent)` store; the caller's Conf proof on `a.child.next = node` must fail (`Conf: Create`). If the frontend/verifier rejects `x.child = Child()` in the callee-only program for an unrelated reason, adapt to another legal class-valued field write or add a well-typed MIR-level callee that overwrites the class-valued field through its argument; prove the callee-only program clean first and record the evidence class.
- `case1_fresh_write_callee_only`: `Box { n: i32 }` + `fun touch(p: ArenaRef<Parent>) { val b = Box(0)\n    b.n = 1 }` + main that calls `touch(Parent(Child()))`; `case1_fresh_write` inserts the same `touch(parent)` call into `NESTED`.
- `case1_wrapper_argument_write`: `MAX_PARENT` + `fun relay(p: ArenaRef<Parent>) { touch(p) }` + `relay(parent)` call.

Purity unit test in `buf_tests.rs` with **reachable bodies** (`main` calls both `wrap` and `relay`; assert every body exists):

```rust
#[test]
fn the_effect_summary_marks_only_field_preserving_callees() {
    let (tcx, bodies) = program_bodies(EFFECT_SUMMARY_PROGRAM);
    let names: Vec<&str> = bodies.iter().map(|b| b.name.as_str()).collect();
    for want in ["H.fresh", "wrap", "touch", "relay", "main"] {
        assert!(names.contains(&want), "fixture body {want} is not reachable from main: {names:?}");
    }
    let sums = Summaries::of(&bodies, &tcx);
    assert!(sums.preserves_field_owners("H.fresh"), "fresh allocation in receiver arena only");
    assert!(sums.preserves_field_owners("wrap"), "forwards a preserving callee");
    assert!(!sums.preserves_field_owners("touch"), "writes a class field of a fresh Box");
    assert!(!sums.preserves_field_owners("relay"), "calls an effectful callee");
    assert!(!sums.preserves_field_owners("main"), "calls an effectful callee (relay)");
}

#[test]
fn body_classifier_rejects_projected_moves_and_projected_call_destinations() {
    // Build a minimal clean preserving `touch(p: H) { }` Body and an `empty` pure callee summary, then edit ONE thing:
    // (1) an intrinsic/RefOp argument `Operand::Move(projected place)` (walk reports Use::Op, not Consume) => false;
    // (2) a `TermKind::Call { dest: projected place }` to a preserving callee => false even with callee in the summary;
    // (3) same Call with `dest` bare and args all Copy/Const => true (control).
    // Use parsed real locals/places so the MIR is well-typed; assert `body_preserves_field_owners(body, &sums)` directly.
}
```

`EFFECT_SUMMARY_PROGRAM`: `H { n, fresh }`, `S { buf, n }`, `Box { n }`, `wrap(h) { return h.fresh(2) }`, `touch(p: H) { val b = Box(0)\n    b.n = 1 }`, `relay(p: H) { touch(p) }`, `main` = `unsafe { val h = H(0); val s = S(wrap(h), 0); relay(h); return 0 }`. This fixes the reachability flaw: `relay` and `touch` are called from `main` so monomorphization emits them.

**Step 2: Run RED.**

```bash
nice -n 19 cargo test -j1 --features codegen --test executable_gate -- --test-threads=1 > /tmp/b440-t2-red-gate.log 2>&1; echo "gate=$?"
```

Expected: pure-call positive FAILS (`Conf: Create` on base); negatives PASS on base and their callee-only cleanliness/reachability assertions PASS; unit test FAILS on missing `preserves_field_owners`/`body_preserves_field_owners`/classifier behavior.

**Step 3: Implement fail-closed classifier (GREEN).**

`Summaries`:

```rust
#[derive(Clone, Default, Debug)]
pub struct Summaries {
    /// Callee name -> index (among its arguments) of the argument whose arena holds the returned buffer.
    buf: BTreeMap<String, usize>,
    /// Callees whose whole MIR is proven to preserve every class field of every caller-reachable object (#440 case 1).
    /// Missing = unknown = false (fail closed).
    field_preserving: BTreeSet<String>,
}

impl Summaries {
    pub fn preserves_field_owners(&self, callee: &str) -> bool {
        self.field_preserving.contains(callee)
    }
}
```

Exhaustive allowlist classifier — every enum and every `Operand` is matched without a wildcard so a future variant fails to compile until audited. `Operand::Move(p)` is a consume/mutation for a projected place regardless of whether `walk` reports it as `Use::Op` or `Use::Consume`:

```rust
fn operand_preserves(op: &Operand) -> bool {
    match op {
        Operand::Const(_) | Operand::Copy(_) | Operand::Reborrow(_) => true, // readings only
        Operand::Move(p) => p.is_bare(), // moving out of a field/slot mutates it: not preserving
    }
}

fn rvalue_preserves_fields(r: &Rvalue) -> bool {
    match r {
        Rvalue::Use(op) => operand_preserves(op),
        Rvalue::Binary(_, a, b) => operand_preserves(a) && operand_preserves(b),
        Rvalue::Unary(_, a) | Rvalue::Cast(a, _) => operand_preserves(a),
        Rvalue::Len(_) => true,
        Rvalue::Slice { base, lo, hi } => operand_preserves(base) && operand_preserves(lo) && operand_preserves(hi),
        Rvalue::Closure { .. } => false, // environment allocation/captures are not audited as field-preserving (fail closed)
    }
}

fn ref_op_preserves_fields(op: &RefOp) -> bool {
    match op {
        RefOp::Create { dst, object, .. } => dst.is_bare() && operand_preserves(object),
        RefOp::Clone { dst, src } => dst.is_bare() && operand_preserves(src),
        RefOp::Rehome { dst, value, .. } => dst.is_bare() && operand_preserves(value),
        RefOp::Store { slot, value, .. } => slot.is_bare() && operand_preserves(value), // projected slot write mutates a field
        RefOp::MoveOut { dst, src } => dst.is_bare() && src.is_bare(),
        RefOp::Drop(v) => v.place().is_none_or(|p| p.is_bare()),
        RefOp::Eq { dst, lhs, rhs } => dst.is_bare() && operand_preserves(lhs) && operand_preserves(rhs),
        RefOp::Count { dst, value, .. } => dst.is_bare() && operand_preserves(value),
        RefOp::IsNone { dst, value } => dst.is_bare() && operand_preserves(value),
    }
}

fn intrinsic_preserves_fields(op: IntrinsicOp) -> bool {
    match op {
        IntrinsicOp::PrintInt | IntrinsicOp::PrintlnInt | IntrinsicOp::PrintStr | IntrinsicOp::PrintlnStr | IntrinsicOp::StringEq | IntrinsicOp::Utf8Valid | IntrinsicOp::StrongCount | IntrinsicOp::WeakCount | IntrinsicOp::BufAlloc | IntrinsicOp::BufEmpty | IntrinsicOp::BufCap | IntrinsicOp::SlotLoad | IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw | IntrinsicOp::ArenaOf | IntrinsicOp::StringFromUtf8 | IntrinsicOp::Concat => true,
        IntrinsicOp::SlotStore | IntrinsicOp::SlotTake | IntrinsicOp::SlotDrop | IntrinsicOp::BufGrow | IntrinsicOp::SegGrow => false,
    }
}

fn stmt_preserves_fields(s: &StmtKind) -> bool {
    match s {
        StmtKind::StorageLive(_) | StmtKind::StorageDead(_) | StmtKind::RegionEnter(_) | StmtKind::RegionExit(_) | StmtKind::RegionReset { .. } | StmtKind::ArenaCreateDynamic { .. } | StmtKind::ObservationRegister { .. } | StmtKind::ObservationRelease(_) | StmtKind::RegisterStrongRoot { .. } | StmtKind::CollectionSafepoint => true, // audit: no class-field slot write; callee-owned region effects only
        StmtKind::Observe { value, .. } => operand_preserves(value),
        StmtKind::RegisterDrop { place, .. } => place.is_bare(), // projecting a field drop would mutate the field slot
        StmtKind::Alloc { dst, .. } => dst.is_bare(), // fresh storage only
        StmtKind::Borrow { dst, src, rw } => dst.is_bare() && (!*rw || src.is_bare()), // mutable borrow of a field is a potential field write
        StmtKind::Move { dst, src } => dst.is_bare() && src.is_bare(),
        StmtKind::Assign(dst, r) => dst.is_bare() && rvalue_preserves_fields(r),
        StmtKind::Ref(op) => ref_op_preserves_fields(op),
        StmtKind::Intrinsic { dst, op, args, .. } => dst.as_ref().is_none_or(Place::is_bare) && intrinsic_preserves_fields(*op) && args.iter().all(operand_preserves),
        StmtKind::CopyInto { .. } | StmtKind::Promote { .. } => false,
    }
}

/// Whole-body fail-closed audit (#440 case 1). A body is preserving only if every statement/terminator is on the
/// allowlist, every named `Call` callee is itself `field_preserving`, every operand (including `Use::Op(Move(..))` from
/// `RefOp`/`Intrinsic` args) preserves, the call destination is a bare local (its write is the caller's own, not the
/// callee's), and no `Def`/`Consume`/`Op(Move)` names a projected place (belt).
fn body_preserves_field_owners(body: &Body, sums: &Summaries) -> bool {
    let mut clean = true;
    for b in &body.blocks {
        for s in &b.stmts {
            if !stmt_preserves_fields(&s.kind) {
                clean = false;
            }
            s.kind.walk(&mut |u| {
                let bad = matches!(u, Use::Def(p) | Use::Consume(p) if !p.is_bare())
                    || matches!(u, Use::Op(Operand::Move(p)) if !p.is_bare());
                if bad {
                    clean = false;
                }
            });
        }
        if let Some(t) = &b.term {
            let ok = match &t.kind {
                TermKind::Goto(_) | TermKind::Switch { .. } | TermKind::Match { .. } | TermKind::Return | TermKind::Unreachable | TermKind::Abort(_) => true,
                TermKind::Call { callee, args, dest, .. } => {
                    dest.is_bare() && sums.field_preserving.contains(callee) && args.iter().all(operand_preserves)
                }
                TermKind::CallClosure { .. } => false,
            };
            if !ok {
                clean = false;
            }
            t.kind.walk(&mut |u| {
                let bad = matches!(u, Use::Def(p) | Use::Consume(p) if !p.is_bare())
                    || matches!(u, Use::Op(Operand::Move(p)) if !p.is_bare());
                if bad {
                    clean = false;
                }
            });
        }
    }
    clean
}
```

Audit table (kept as a comment next to the classifier and summarized in the evidence file):

- **preserve:** `StorageLive/Dead` (local lifetime only); `RegionEnter/Exit/Reset` (lexical to this body; a callee cannot exit/reset a caller region; destruction touches callee-owned storage only, caller's own region events clear `fo`); `ArenaCreateDynamic` (callee-local arena; parent metadata only); `ObservationRegister/ObservationRelease/RegisterStrongRoot` (ref/GC bookkeeping in arena metadata, no class-field slot write; registrations fire when the owning arena dies, where the caller already clears `fo`); `CollectionSafepoint` (read/poll); `Observe { value, .. }` only if `operand_preserves(value)`; `RegisterDrop { place, .. }` only if `place.is_bare()`; bare `Alloc` (fresh storage only); `Borrow` bare dst and, for `rw`, bare src (a mutable borrow of a field is a potential field write); `Move` bare dst+src; `Assign` bare dst with scalar/`Use` reads where `Operand::Move` is bare-only (`operand_preserves`); `Ref` Create/Clone/Rehome/Eq/Count/IsNone bare dst and all operands preserve; `MoveOut` bare dst+src; `RefOp::Store` bare slot and value preserves; `Drop` bare operand.
- **preserve (whitelisted intrinsics):** `PrintInt`, `PrintlnInt`, `PrintStr`, `PrintlnStr`, `StringEq`, `Utf8Valid`, `StrongCount`, `WeakCount`, `BufAlloc`, `BufEmpty`, `BufCap`, `SlotLoad`, `SlotView`, `SlotViewRw`, `ArenaOf`, `StringFromUtf8`, `Concat` — read metadata, print, allocate fresh storage or create a view; **all args must satisfy `operand_preserves`** (a `Move(projected)` arg is effectful).
- **effect (reject):** `CopyInto`/`Promote`; projected `Def`/`Consume` and `Op(Move(projected))` (belt); non-bare dst on `Alloc`/`Borrow`/`Assign`/`Move`/intrinsic; `Move` from projected place anywhere; `Rvalue::Closure`; projected `RefOp::Store` slot or projected `Drop`; `SlotStore`, `SlotTake`, `SlotDrop`, `BufGrow`, `SegGrow`; `TermKind::CallClosure`; `TermKind::Call` with projected `dest`, a non-preserving argument operand, or any callee absent from `field_preserving` (unknown/external/duplicate/recursive/closure).
- **terminators:** `Goto`, `Switch`, `Match`, `Return`, `Unreachable`, `Abort` preserve; `Call` only with bare `dest`, all preserving args, and a `field_preserving` callee. Every match is exhaustive (no wildcard) so a new enum/operand variant fails to compile until classified.

In the `Summaries::of` SCC loop, for each non-recursive single-body SCC, compute `field_preserving` before `buf_summary`:

```rust
let body = unique[name];
if body_preserves_field_owners(body, &sums) {
    sums.field_preserving.insert(name.to_string());
}
if let Some(i) = buf_summary(body, tcx, &sums) {
    sums.buf.insert(name.to_string(), i);
}
```

In `block` (:1295-1298):

```rust
// #440 case 1: keep `fo` only across a call whose callee is proven field-preserving (fail closed otherwise).
let may_write_fields = match &t.kind {
    TermKind::Call { callee, .. } => !self.sums.preserves_field_owners(callee),
    TermKind::CallClosure { .. } => true,
    _ => false,
};
if may_write_fields {
    st.fo.clear();
}
```

**Step 4: Run GREEN + regressions.**

```bash
nice -n 19 cargo test -j1 --features codegen --test executable_gate -- --test-threads=1 > /tmp/b440-t2-gate.log 2>&1; echo "gate=$?"
nice -n 19 cargo test -j1 --features codegen --lib mir::lease -- --test-threads=1 > /tmp/b440-t2-lease.log 2>&1; echo "lease=$?"
```

Expected PASS; no other pre-existing negative flips; if one does, stop and investigate (do not edit the negative).

**Step 5: Mutations (unique IDs, compile first, record exact failing assertion).**
- C1-M1: `block` clears `st.fo` unconditionally → `a_call_that_writes_no_class_field_keeps_every_field_owner_fact` fails.
- C1-M2 (also H-439-12): `preserves_field_owners` always returns `true` → argument-reachable class-valued negative, policy negative and wrapper negative fail (accepted instead of rejected).
- C1-M3: `body_preserves_field_owners` returns `true` for every stmt/term (skip classifier) → `a_call_that_replaces_the_class_valued_field_used_by_the_conf_proof_drops_the_field_owner_fact` fails.
- C1-M4: call purity ignores callee summary (`TermKind::Call` treated as preserving unconditionally) → wrapper negative fails (`relay` body has no local write).
- C1-M5: `operand_preserves` returns `true` for every `Operand` (including projected `Move`) and the belt drops the `Op(Move(non-bare))` clause → `body_classifier_rejects_projected_moves_and_projected_call_destinations` (the Move arm) and any source/MIR callee moving out of a projected argument fail.
- C1-M6: `TermKind::Call` arm drops the `dest.is_bare()` check → `body_classifier_rejects_projected_moves_and_projected_call_destinations` fails on its projected-dest case even though the callee is in `field_preserving`.

**Step 6: Commit** `fix: executable-gate precision case 1 — fail-closed call effect summary (#440)`.

## Task 3: Case 2 — per-iteration object identity at repeated allocation sites

**Objective:** `oid[l] = site` is a must-fact set by a bare object `Alloc`, agreed at joins, and cleared for every local when that site allocates again; `site_of` consults `oid` first and keeps the `pts`-singleton + `!repeated` fallback. Arena identity (`f`), pointer provenance (`pv`, `refs`, `ref_old`, `rooted`) and object identity (`oid`) stay separate fields with separate writers.

**Files:**
- Modify: `src/mir/lease.rs` (`S.oid` doc :291-292, `Ctx::site_of` :962-965, `StmtKind::Alloc` arm :2069-2074, `Alloc` state block :2306-2318)
- Modify: `tests/executable_gate.rs` (:114-119 flip + negative)
- Modify: `src/mir/lease/buf_tests.rs` / `lease.rs` tests (adversarial identity tests)
- Modify: `tests/common/gate_fixtures.rs`, `tests/executable_gate_emission.rs`

**Step 1: RED tests.**

Flip the case 2 fixture (:114-119):

```rust
#[test]
fn a_site_allocated_in_a_loop_keeps_the_object_identity_of_this_iteration() {
    // #440 case 2 (was `a_site_that_allocates_more_than_once_has_no_object_identity`).
    assert_clean(&gate_fixtures::case2_loop_site());
}
```

Add source-backed negative (`case2_after_loop()`, exact source in `gate_fixtures`; `escaped` initialized before loop and reassigned inside; use `if val (x = escaped) { x.child.next = node }` after the loop; adjust move/copy spelling until the rejection is the intended `Conf: Create`, otherwise move the negative to a well-typed MIR test — never keep a vacuous source test):

```rust
#[test]
fn an_object_used_after_the_loop_has_no_iteration_identity() {
    assert_rejected(&gate_fixtures::case2_after_loop(), "Conf: Create");
}
```

Adversarial state/MIR tests in the lease test module (use real parsed bodies/statements and `cx.stmt`/`join`, not opaque ids where a real MIR shape can be built):

1. `an_allocation_names_the_newest_instance_and_a_second_allocation_clears_older_local_copies` — run the `Parent` `Alloc` statement on a state with `oid[old]=site` and a copied alias `alias` also `oid[alias]=site`, plus `fo[(site, 0)]`; after `cx.stmt`: `oid[dst]=Some(site)`, `oid[old]=None`, `oid[alias]=None`, `fo` for the site gone.
2. `a_reallocation_clears_identity_derived_through_create_clone_rehome_and_observe` — build/parse programs producing each handle op on an object at site `s` (or well-typed `StmtKind::Ref(RefOp::Create/Clone/Rehome)` / `Observe` statements using real places from a parsed body), run them so the handle gets `oid=s`, then run an `Alloc` at the same site: handle's `oid` is `None`. Run `Create`/`Observe` again from the old alias: `site_of` returns `None` because `oid` is absent and `pts` fallback is blocked by `repeated`.
3. `invalidated_identity_is_not_reconstructed_from_pts_or_reference_ops` — assert the old alias still has `pts` containing the site and `repeated` contains the site; assert `site_of(old) == None`; run `RefOp::Create` from the old alias and assert the resulting `oid == None`; run `Observe`/`Clone` on a handle whose `oid` was cleared and assert `None`.
4. `identity_is_agreed_at_joins_never_unioned` — direct `join` tests: `Some(s)` with absent → absent; `Some(s)` with `Some(t)` → absent; `Some(s)` with `Some(s)` → `Some(s)`. Real-MIR variant: join states before/after a conditional allocation branch; the use site has no identity.
5. `identity_does_not_leak_into_arena_facts_or_provenance` — run `Alloc`/re-alloc and assert `f`, `pv`, `refs`, `ref_old`, `rooted` are not written from `oid`; assert `site_of` is the only reader of `oid` except `kill`/`copy`/`Observe` propagation (`grep` audit recorded).
6. `a_conditional_reallocation_drops_the_identity_at_the_join` — state/MIR-level: two states (branch allocated site `s` vs branch not) joined; `oid` absent on the join; using a class field fact after the join is rejected (`verify_executable_with` finding `Conf: Create` via a well-typed MIR body if source is not expressible).
7. `an_identity_from_an_inner_loop_does_not_escape_the_outer_iteration` — nested-loop state/MIR or source fixture; after inner-loop exit/outer back-edge, `oid` absent; field use rejected.
8. `adversarial_old_alias_across_repeated_allocations` — loop source with `saved = parent` assignment inside loop and a use through `saved` after another allocation; source if expressible else MIR-level negative asserting named finding (record evidence class).

**Soundness argument to record in the plan/evidence file:**

> Invariant: `oid[l] = s` ⇒ `l` names the unique live object allocated at site `s` that `fo[(s, ·)]`/`fv` describe. (i) `Alloc` at site `s` sets `oid[dst]=s` and clears every existing `oid == s` before applying gens. (ii) Copies and reference operations derive `oid` only from a value already identified for `s`: bare `copy` and `Clone`/`Rehome` copy `st.oid`; `Create` and `Observe` use `site_of` (which reads `oid` first, and whose `pts` fallback refuses any site in `repeated`); a handle derived from an old alias has no `oid` to copy. (iii) `kill` removes `oid` on redefinition. (iv) `join` keeps `oid` only when both paths agree (`agree`), so a path that did not execute the allocation, or executed another site, cannot retain it. (v) every site executed more than once is in `repeated` (may-fact union at joins; `fo_transfer` inserts on any re-execution), so `pts` fallback can never identify a repeated site; `site_of`'s `oid` path is only populated by the rules above. (vi) `f`, `pv`, `refs`, `ref_old`, `rooted` are never assigned from `oid`; object identity, arena identity and pointer provenance remain separate must-facts.

**Step 2: Run RED.**

```bash
nice -n 19 cargo test -j1 --features codegen --test executable_gate a_site_allocated_in_a_loop_keeps_the_object_identity_of_this_iteration -- --test-threads=1
nice -n 19 cargo test -j1 --features codegen --test executable_gate an_object_used_after_the_loop_has_no_iteration_identity -- --test-threads=1
nice -n 19 cargo test -j1 --features codegen --lib -- allocation_names_the_newest_instance a_reallocation_clears_identity invalidated_identity_is_not_reconstructed identity_is_agreed_at_joins identity_does_not_leak a_conditional_reallocation an_identity_from_an_inner_loop adversarial_old_alias -- --test-threads=1
```

Expected: positive FAILS (`Conf: Create`); source negative PASSES on base; adversarial unit tests FAIL on missing `oid` set/clear behavior (each for the intended assertion).

**Step 3: Implement (GREEN).**

```rust
/// The single allocation site `l` names: the newest instance recorded by `oid` (set at `Alloc`, agreed at joins, cleared
/// for every local when the site allocates again), or a single `pts` candidate of a site that never ran twice.
fn site_of(st: &S, l: Local) -> Option<u32> {
    if let Some(site) = st.oid.get(&l) {
        return Some(*site);
    }
    let site = st.pts.get(&l).filter(|m| m.len() == 1).and_then(|m| m.iter().next().copied()).filter(|s| *s != UNTRACKED)?;
    (!st.repeated.contains(&site)).then_some(site)
}
```

`StmtKind::Alloc` match arm:

```rust
StmtKind::Alloc { dst, arena, .. } if dst.is_bare() => {
    fresh_obj = Some(dst.local);
    let mut g = Gen::new(dst.local);
    g.own = self.resolve(arena, region, st);
    g.oid = Some(site);
    gens.push(g);
}
```

In the `Alloc` state block (:2306-2318), before applying `gens` (and regardless of `dst.is_bare()` so it mirrors `fo_transfer`'s site clear):

```rust
if let StmtKind::Alloc { .. } = &s.kind {
    // A new instance of this site: no earlier local/handle may keep claiming to name the object `fo[(site, *)]` describes.
    st.oid.retain(|_, o| *o != site);
}
```

Keep `building`/`pts`/`repeated` handling untouched; update `S.oid`/`fo` comments (:291-299) to this invariant; audit that no other field is written from `oid`.

**Step 4: Run GREEN + regressions.**

```bash
nice -n 19 cargo test -j1 --features codegen --test executable_gate -- --test-threads=1 > /tmp/b440-t3-gate.log 2>&1; echo "gate=$?"
nice -n 19 cargo test -j1 --features codegen --lib mir::lease -- --test-threads=1 > /tmp/b440-t3-lease.log 2>&1; echo "lease=$?"
```

Expected PASS; existing `a_site_that_may_run_twice_names_no_single_object`, `two_parents_*`, `a_join_keeps_only_the_object_facts_both_paths_agree_on` unchanged.

**Step 5: Mutations.**
- C2-M1: omit `g.oid = Some(site)` at `Alloc` → positive LL test fails.
- C2-M2: omit `st.oid.retain(|_, o| *o != site)` → `an_allocation_names_the_newest_instance_and_a_second_allocation_clears_older_local_copies` and `a_reallocation_clears_identity_derived_through_create_clone_rehome_and_observe` fail.
- C2-M3: gate `oid` by `!st.repeated.contains(site)` in `site_of` → positive LL test fails.
- C2-M4 (also H-439-11): drop `!st.repeated.contains(&site)` from the `pts` fallback → `a_site_that_may_run_twice_names_no_single_object` and `invalidated_identity_is_not_reconstructed_from_pts_or_reference_ops` fail.
- C2-M5: `join` unions `oid` (keep entries from either side instead of `agree`) → `a_join_keeps_only_the_object_facts_both_paths_agree_on` and `identity_is_agreed_at_joins_never_unioned` fail.

**Step 6: Commit** `fix: executable-gate precision case 2 — per-iteration object identity at repeated sites (#440)`.

## Task 4: Case 4 — class-qualified field keys with separate alias class and exact path

**Objective:** Represent a field place by both its conservative storage alias class and its exact access path. `may_alias`/`key_dead`/`relocate` use only the alias class `(declaring monomorphized class, terminal field index)`; exact place identity `(base local, alias class, full class+field path id, nested flag)` is used only for exact bookkeeping (`revived`, `forget`). Explicit relocation marks always beat `revived`; `revived` applies only to single-step places (`nested == false`) and is invalidated on projected writes, local defs/consumes, non-preserving calls and relocations. Single-step fields are keyed in this task; Task 5 lifts the single-step cap for nested paths without adding nested revival.

**Files:**
- Modify: `src/mir/lease.rs` (`BufKey` :101-106; `Ctx` :443-465 add `classes`, `paths`, `aliases`; `make_ctx` :528-556; `Ctx::field_key` :890-895 becomes `&self` method + `revive_key`; call sites `:1939, :1985, :2003, :2010, :2286, :2640, :2664`; test Ctx literals `:2775, :2859`)
- Modify: `src/mir/lease/storage.rs` (`Store`/`BufKey` usage; `may_alias :163-176`; `forget :201-216`; `key_dead :218-224`; `loaded :338`; `publish :346`; `source_of :366`; `relocate :378-421`; `revive :424-431`; `join :274-300`; docs; add `invalidate_revived_fields`)
- Modify: `src/mir/lease/storage_laws.rs`, `storage_model.rs`, `buf_tests.rs`
- Modify: `tests/executable_gate.rs`, `tests/common/gate_fixtures.rs`

**Representation:**

```rust
/// A buffer storage identity.
/// - `Site`: a new allocation.
/// - `Field { base, class, path, nested }`: `class` is the interned conservative storage alias class
///   `(declaring monomorphized class of the terminal field, terminal field index)`; two field storages may alias iff their
///   `class` is equal (bases and access paths never prove disjointness). `path` is the interned full class-qualified access
///   path, `base` the root local, and `nested` is true when the place has more than one class-field step. `base`/`path`/
///   `nested` are exact bookkeeping only (`revived`/`forget`); nested places are never revived.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum BufKey {
    Site(u32),
    Field { base: Local, class: u32, path: u32, nested: bool },
}
```

Ctx interner fields:

```rust
classes: std::cell::RefCell<BTreeMap<String, u32>>,      // monomorphized class-instance name -> id
paths: std::cell::RefCell<BTreeMap<Vec<u32>, u32>>,     // exact (class id, field index, ...) path -> id
aliases: std::cell::RefCell<BTreeMap<(u32, u32), u32>>, // (terminal class id, terminal field index) -> alias class id
```

`Ctx` methods:

```rust
fn class_slot(&self, class: &str) -> u32 { /* intern monomorphized class name -> id */ }
fn path_id(&self, sig: Vec<u32>) -> u32 { /* intern exact (class id, field index, ...) path -> id */ }
fn alias_slot(&self, class: u32, field: u32) -> u32 { /* intern (terminal class id, terminal field index) -> id */ }

/// The field place's key: exact full path + base + nested flag for bookkeeping, terminal (declaring class, index) alias
/// class for storage relations. Task 4 caps at one class-field step; Task 5 lifts the cap for nested paths.
fn field_key(&self, p: &Place) -> Option<BufKey> {
    let mut ty = self.body.local(p.local)?.ty;
    let mut path_sig: Vec<u32> = Vec::new();
    let mut terminal: Option<(u32, u32)> = None;
    let mut steps = 0usize;
    for pr in &p.proj {
        match pr {
            Proj::Deref => {}
            Proj::Field(i) => {
                if !path_sig.is_empty() { return None; } // Task 5 removes this cap
                let class = crate::mono::class_instance_name(self.tcx, self.tcx.deref_ty(ty))?;
                let class_id = self.class_slot(&class);
                path_sig.push(class_id);
                path_sig.push(*i);
                terminal = Some((class_id, *i));
                ty = *self.body.classes.get(&class)?.get(*i as usize)?;
                steps += 1;
            }
            _ => return None,
        }
    }
    let (tc, ti) = terminal?;
    Some(BufKey::Field { base: p.local, class: self.alias_slot(tc, ti), path: self.path_id(path_sig), nested: steps > 1 })
}

/// Exact field key usable for `revived` bookkeeping: single class-field steps only. Nested places return None so a
/// holder/prefix replacement can never leave a stale nested revival (nested revival is deferred outside #440).
fn revive_key(&self, p: &Place) -> Option<BufKey> {
    match self.field_key(p)? {
        k @ BufKey::Field { nested: false, .. } => Some(k),
        _ => None,
    }
}
```

Update the seven `Self::field_key(...)` call sites to `self.field_key(...)`; `revive.extend(...)` call sites (`copy`, `intrinsic`, etc.) use `self.revive_key(...)` instead; add the three interner fields with `Default::default()` in `make_ctx` and the two test `Ctx { .. }` literals.

**Storage-relation rules to implement and test (audit of every consumer):**

| Consumer | Rule under the revised representation |
|---|---|
| `may_alias` | `Known(Field { class: c1, .. }), Known(Field { class: c2, .. }) => c1 == c2` (same terminal declaring class + field index ⇒ may alias regardless of base/path; different classes or indices are disjoint). Other alternatives unchanged. |
| `key_dead(k)` | `Field { class, .. }`: `let dead_mark = self.dead.iter().any(\|d\| matches!(d, Field { class: c, .. } if c == class)); dead_mark \|\| (self.any_field_dead && !self.revived.contains(k))`. **Explicit relocation marks always win**; `revived` only shields `any_field_dead`. `Site`: `self.dead.contains(k)` unchanged. |
| `revive(k)` | `Field { nested: false, .. }` → `self.revived.insert(*k)` (exact base+path+class, single-step only). `Field { nested: true, .. }` → no-op (never revived). `Site` → `self.dead.remove(k)` unchanged. |
| `relocate(src, ..)` | `Store::Known(Field { class, .. })` → `self.dead.insert(*k)` and `self.revived.retain(\|r\| !matches!(r, Field { class: c, .. } if *c == class))`. `Known(Site)`/`Empty(site)` unchanged. `Unrecorded\|Entry` → `any_field_dead = true; revived.clear()`. `aliases` uses `may_alias`; field source `alts` uses exact key from `source_of`. |
| `invalidate_revived_fields()` (new, `Bufs`) | `self.revived.clear()` (all `revived` entries are field keys). Called in `stmt` before applying the statement's own `revive` list when the statement (a) has a projected `Def`/`Consume` (`field_write`) or is `CopyInto`/`Promote` (prefix/holder field write), or (b) has any `Use::Def(p)`/`Use::Consume(p)` for a bare local (redefinition/holder-alias change; `forget`/`kill` also clears that base's revived); and in `block` at a `TermKind::Call` whose callee is not `field_preserving` or at `CallClosure` (call-mediated field write). The statement's own store then re-adds only its exact single-step `revive_key` at the end. |
| `forget(l)` | dead `Field { base: l, class, path, nested }` → same with `base: Local(u32::MAX)` (alias class preserved); `revived.retain(\|k\| !matches!(k, Field { base: b, .. } if *b == l))`. |
| `publish(src, field)` | renames every name's `Known(Site(k))` to `Known(field_exact)`; `published` keys unchanged (Site only). Store destination key comes from exact `field_key(dst)`; no change to publication assumption. |
| `loaded(field)` | `Some(k)` → `Fact::of(Known(k))` with `consumed = self.key_dead(&k)` (class-aware); `None` → `Unrecorded` unchanged. |
| `source_of(name, field, ..)` | field source → `alts = {Known(exact key)}`; relocation logic above marks alias class dead. |
| `join(Bufs)` | `dead` union, `revived` intersection (must-fact; exact keys), `any_field_dead` OR, names join unchanged. A revived exact key survives only if both paths stored that exact place and neither invalidated it. |
| holder reassignment | `kill(h)` runs `st.bufs.forget(h)` and `fo_transfer`/`fo_write` handle `fo`/`fv`; projected writes and local defs clear `revived`; dead alias-class marks persist conservatively. Tested at transfer level. |
| `allocate`/`make_empty` | `dead.remove(&key)` for `Site` keys unchanged; `born`/`published` Site-keyed unchanged. |

**Step 1: RED tests.** Add to `tests/executable_gate.rs` (via `gate_fixtures`):

```rust
#[test]
fn a_grown_field_of_one_class_does_not_consume_a_same_index_field_of_another_class() {
    assert_clean(&gate_fixtures::case4_other_class());
}

#[test]
fn a_same_index_field_of_another_class_can_be_read_after_a_grow() {
    assert_clean(&gate_fixtures::case4_other_class_read());
}

#[test]
fn a_grown_field_of_the_same_class_still_rejects_a_same_index_field_through_an_alias() {
    assert_rejected(&gate_fixtures::case4_same_class_alias(), "is passed to a call but names a buffer whose storage may have been relocated");
}
```

`case4_other_class`: `class Other { n: i32\n    buf: Buf<i32> }`, `class H { n: i32\n    buf: Buf<i32>\n    unsafe fun take(x: Buf<i32>): i32 { return x.cap() }\n    unsafe fun run(other: Other): i32 { this.buf = bufAlloc::<i32>(arenaOf(this), 1)\n        val local = this.buf\n        val grown = bufGrow(&local, 2)\n        return this.take(other.buf) } }`, main constructs `H(0, bufEmpty::<i32>())`, `Other(0, bufEmpty::<i32>())` and calls `h.run(o)`. `case4_other_class_read` uses `other.buf.cap()` instead of `take`. `case4_same_class_alias` uses `run(other: H)` and main `h.run(h)`.

Add alias-class negative controls and **transfer-level** revival tests (run `cx.stmt`/`cx.block`/`join` on real parsed MIR statements/terminators; direct `Bufs::revive` unit tests are in addition, not a substitute):

- `a_direct_and_a_nested_access_to_the_same_terminal_field_are_one_alias_class` — parse `class Child { buf: Buf<i32> }\nclass H { n: i32\n scratch: Buf<i32>\n child: Child\n other: Child }`, take real places for `c.buf` (local `c: Child` alias), `this.child.buf`, `this.other.buf`, `this.scratch`; assert `k_direct.class == k_nested.class == k_other_nested.class`, `k_nested.class != k_scratch.class`; exact `path` ids differ; `k_nested.nested == true`, `k_direct.nested == false`; mark dead under one alias class and assert `cx.is_dead` true for nested/other/direct and `loaded` consumed; scratch stays live.
- `a_local_alias_of_the_nested_holder_shares_the_alias_class` — place for `c.buf` where `c = copy this.child` vs `this.child.buf`: same alias class, cross-dead; if source cannot reach the gate stage, build executable MIR (`Body` with the copy + grow) and assert `verify_executable_with` rejects later read with the intended T1 finding and `emit_module_from` rejects `invalid MIR`.
- `different_nested_paths_reaching_the_same_terminal_field_alias_conservatively` — `this.child.buf` vs `this.other.buf`: same alias class, cross-dead; plus a model/state case where the two holder fields actually alias (same Child object copied).
- **`prefix_replacement_invalidates_revived_field` (transfer-level)** — real parsed H body with `scratch: Buf<i32>` and `child: Child`. State with `any_field_dead = true`; run the statement storing a fresh allocation into `this.scratch` (single-step) so `cx.stmt` adds exact `revived`; assert `!cx.is_dead(&st, &scratch_place)`. Then run the real MIR statement `this.child = Child(...)` (projected class-field write, no redefinition of `this`); assert `st.bufs.revived` no longer contains the key and `cx.is_dead(&st, &scratch_place)` is true (prefix/holder write invalidated revival); then a fresh store into `this.scratch` revives it again (exact single-step).
- **`alias_mediated_holder_write_invalidates_revived_field` (transfer-level)** — after reviving `this.scratch`, copy the holder to an alias local (`y = this`) and run a projected field write through the alias (`y.child = Child(...)` or `y.scratch = fresh`) via `cx.stmt`; assert revived cleared and original scratch dead (holder change through an alias).
- **`call_mediated_replacement_invalidates_revived_field` (transfer-level)** — after reviving `this.scratch`, run a real terminator block with `TermKind::Call` to a non-preserving callee (or a parsed body's call to `touch` writing through an argument) via `cx.block`; assert `st.bufs.revived` cleared and scratch `is_dead` true. Control: a call to a `field_preserving` callee keeps it.
- **`join_drops_revived_fact_when_only_one_path_keeps_it` (transfer-level)** — execute two paths/states after revival: one keeps the exact revival, the other runs a prefix/alias/call invalidation or writes something else; `join` both states and assert the joined `revived` lacks the key and the place is dead; when both paths keep the same exact single-step revival, join preserves it.
- **`nested_field_store_never_revives` (transfer-level)** — `cx.revive_key(&nested_place) == None`; state with `any_field_dead = true`; run a real store into `this.child.buf` (or the corresponding MIR statement if the owner proof rejects source; use well-typed MIR/state) and assert no nested key entered `revived` and `cx.is_dead` for the nested place stays true; only a single-step store revives.
- **`explicit_relocation_mark_overrides_a_revived_exact_key`** — direct Bufs law + transfer-level variant: after `any_field_dead` and exact single-step `revive(k)`, mark `dead` for another key of the same alias class via `relocate` (real grow through an aliasing place) and assert `key_dead(k)` is true (explicit relocation wins). Also `cx.stmt` grow of a local loaded from the same alias class clears revived.
- **`a_store_revives_only_its_exact_single_step_place`** — after `any_field_dead`, a real single-step store into `this.scratch` revives exactly that place; a nested/aliasing path (`this.child.buf` / different base) stays dead; direct `Bufs::revive` + `revived` join intersection preserve only the exact single-step key; existing `a_store_into_a_field_makes_exactly_that_field_live_again_after_an_unrecorded_relocation` remains unchanged and passes.
- `holder_replacement_after_relocation_stays_conservative` — after a relocation marks Child.buf consumed, run a real MIR assignment/redefinition of the holder; assert new holder's `h.child.buf` remains dead and `forget` preserved the alias class mark; revived for old base dropped.
- `unknown_projections_and_unknown_storage_keep_the_conservative_fallback` — enum payload/`Some`/array element place: `field_key == None` ⇒ `is_dead == some_field_dead`; `mark_fields_dead` dead, recorded field class mark dead, `Site` mark live for no-path place; `Unrecorded` relocation sets `any_field_dead` and clears revived.
- `storage_laws.rs`: update constructors to the struct variant with a helper; define `FIELD = Field { base: Local(90), class: 0, path: 0, nested: false }`, `FIELD2 = Field { base: Local(90), class: 1, path: 1, nested: false }` (different fields ⇒ different alias classes). Add `fields_of_different_alias_classes_never_alias`, `fields_of_the_same_alias_class_may_alias_under_any_base_and_path` (direct `may_alias` truth table: same class any base/path true, different class false), `relocation_dead_marks_match_by_alias_class_and_override_revived`, `revived_intersection_is_exact`, `nested_revive_is_a_noop`. Update `storage_model.rs` `field_key` to `Field { base: Local(90+base), class: f, path: f, nested: false }`: alias class = `(single modelled class, field index f)`, so the model's two fields stay distinct (`class 0` vs `class 1`), not a constant `CLASS0`; record the one-class assumption; C1/C2/C3 invariants must pass, and add a model assertion that fields with different alias classes never alias.
- Add a **transfer-level local-buffer alias test** killed by C4-M4: parse two locals loaded from direct `c.buf` and nested `h.child.buf` (same alias class, different exact paths); run `cx.stmt` grow on one and assert the other `dead(&st, alias_local)` is true (relocation candidate marking uses `may_alias`).

**Step 2: Run RED.**

```bash
nice -n 19 cargo test -j1 --features codegen --test executable_gate a_grown_field_of_one_class_does_not_consume_a_same_index_field_of_another_class -- --test-threads=1
nice -n 19 cargo test -j1 --features codegen --test executable_gate a_same_index_field_of_another_class_can_be_read_after_a_grow -- --test-threads=1
nice -n 19 cargo test -j1 --features codegen --test executable_gate a_grown_field_of_the_same_class_still_rejects_a_same_index_field_through_an_alias -- --test-threads=1
nice -n 19 cargo test -j1 --features codegen --lib mir::lease -- --test-threads=1
```

Expected: both case-4 positives FAIL with the pre-existing T1 relocation finding; same-class negative PASSES on base; new alias/revival/model tests fail to compile or fail assertions until the representation lands.

**Step 3: Implement (GREEN).** Land the `BufKey` struct variant (`nested`), Ctx interners/`field_key` with the single-step cap and `revive_key`, the storage-relation table above (`key_dead` precedence, `revive` nested no-op, `invalidate_revived_fields` calls in `stmt`/`block`, `relocate` cleared revived class), and the model/law updates. Update all `BufKey::Field` constructors in tests/helpers mechanically (`fn fk(base, class, path, nested) -> BufKey`; real-place tests via `cx.field_key`/`cx.revive_key`; lattice tests keep explicit alias-class equality/inequality assertions).

**Step 4: Run GREEN + regressions.**

```bash
nice -n 19 cargo test -j1 --features codegen --test executable_gate -- --test-threads=1 > /tmp/b440-t4-gate.log 2>&1; echo "gate=$?"
nice -n 19 cargo test -j1 --features codegen --lib mir::lease -- --test-threads=1 > /tmp/b440-t4-lease.log 2>&1; echo "lease=$?"
```

Expected PASS; only case 4 positives and new alias/revival tests change; all pre-existing negatives unchanged; record mechanical key-constructor updates in the test-change register.

**Step 5: Mutations.**
- C4-M1: `field_key` alias class uses field index only (`alias_slot(0, i)`) → both case-4 positives fail (H.buf and Other.buf share a class → rejected).
- C4-M2: `may_alias`/`key_dead` compare exact `path` instead of alias `class` → direct-vs-nested, different-nested-paths, holder-alias negatives fail (cross-dead assertions fail / may_alias false).
- C4-M3: `key_dead` Field branch always false → `storage_laws` field tests + model C3 fail.
- C4-M4: `may_alias` returns true for every pair of Field keys → `fields_of_different_alias_classes_never_alias` direct law, the transfer-level local-buffer alias test, and both case-4 positives fail.
- C4-M5: `revive(k)` inserts only `class` into `revived` (or `key_dead` checks `revived` by class) → `a_store_revives_only_its_exact_place_not_another_path_or_object` / `revived_intersection_is_exact` fail.
- C4-M6: drop `invalidate_revived_fields()` calls from `stmt`/`block` (keep revived across prefix/holder/alias/call changes) → `prefix_replacement_invalidates_revived_field`, `alias_mediated_holder_write_invalidates_revived_field`, `call_mediated_replacement_invalidates_revived_field` fail (stale revival accepted as live).
- C4-M7: restore unconditional revived precedence (`if self.revived.contains(k) { return false; }` before dead check) and/or allow `revive` for `nested: true` (drop `revive_key` guard) → `explicit_relocation_mark_overrides_a_revived_exact_key` and `nested_field_store_never_revives` fail.

**Step 6: Commit** `fix: executable-gate precision case 4 — class-qualified field keys with separate alias class (#440)`.

## Task 5: Case 5 — field-path keys for nested projections

**Objective:** Lift the single-step cap so a nested class-field place (`this.child.buf`) gets an exact full path id, `nested: true`, and its terminal alias class `(declaring class of the last field, last field index)`; distinct prefixes to the same terminal field share the alias class (conservatively alias) while `this.scratch` has a different alias class; nested places are never revived (nested revival deferred outside #440); projections without a class-field path (enum payload, `Some`, array element, unknown class) keep the `some_field_dead()` fallback.

**Files:**
- Modify: `src/mir/lease.rs` (`Ctx::field_key` cap removal + `nested` flag, `revive_key` already refuses nested; `is_dead` doc :1931-1945)
- Modify: `src/mir/lease/buf_tests.rs`, `tests/executable_gate.rs`, `tests/common/gate_fixtures.rs`

**Step 1: RED tests.** Add to `tests/executable_gate.rs`:

```rust
#[test]
fn a_nested_field_projection_is_not_dead_when_only_an_unrelated_field_was_relocated() {
    // #440 case 5: `this.child.buf` (class Child, field buf) is unrelated to `this.scratch` (class H, field scratch).
    assert_clean(&gate_fixtures::case5_nested());
}
```

`case5_nested`: `class Child { buf: Buf<i32> }`, `class H { n: i32\n scratch: Buf<i32>\n child: Child\n unsafe fun run(): i32 { val s = this.scratch\n        val grown = bufGrow(&s, 4)\n        return this.child.buf.cap() } }`, main `H(0, bufEmpty::<i32>(), Child(bufEmpty::<i32>()))`, `h.run()`. (The literal `bufGrow(&this.scratch, 4)` is rejected by the frontend per #449; keep the local-copy shape.)

In `buf_tests.rs` replace `a_buffer_reached_through_a_nested_projection_is_dead_when_any_field_may_be` (:823-844) with real-place tests (no opaque numeric keys alone):

```rust
#[test]
fn a_nested_field_path_key_is_exact_for_bookkeeping_and_terminal_for_aliasing() {
    // Parse class Child { buf: Buf<i32> } / class H { n: i32\n scratch: Buf<i32>\n child: Child\n other: Child }
    // and take real places from a method body: `h.child.buf`, `h.other.buf`, a local alias `c.buf`, `h.scratch`.
    let k_child = cx.field_key(&h_child_buf).expect("nested class-field path has a key");
    let k_other = cx.field_key(&h_other_buf).expect("nested class-field path has a key");
    let k_direct = cx.field_key(&c_buf).expect("direct class-field path has a key");
    let k_scratch = cx.field_key(&h_scratch).expect("scratch has a key");
    assert!(matches!(k_child, BufKey::Field { nested: true, .. }));
    assert!(matches!(k_direct, BufKey::Field { nested: false, .. }));
    assert_eq!(k_child.class, k_direct.class, "same terminal declaring class+index");
    assert_eq!(k_child.class, k_other.class, "different prefixes to Child.buf conservatively alias");
    assert_ne!(k_child.class, k_scratch.class, "Child.buf vs H.scratch are different fields");
    assert_ne!(k_child.path, k_other.path, "full paths differ for exact bookkeeping");
    assert_ne!(k_child.path, k_direct.path, "direct vs nested exact paths differ");
    assert_eq!(cx.revive_key(&h_child_buf), None, "nested places are never revived");
    let mut st = s();
    st.bufs.mark_dead(BufKey::Field { base: Local(77), class: k_child.class, path: 0, nested: true });
    for (name, place) in [("nested", &h_child_buf), ("other", &h_other_buf), ("direct", &c_buf)] {
        assert!(cx.is_dead(&st, place), "{name}: same alias class must be dead");
    }
    assert!(!cx.is_dead(&st, &h_scratch), "unrelated field stays live");
    // Exact revival: after any_field_dead, storing into the single-step direct place revives only that exact place.
    let mut st = s();
    st.bufs.mark_fields_dead();
    st.bufs.revive(&k_direct);
    assert!(!cx.is_dead(&st, &c_buf));
    assert!(cx.is_dead(&st, &h_child_buf), "an aliasing/nested path is not exactly revived");
    assert!(cx.is_dead(&st, &h_other_buf));
}

#[test]
fn a_projection_without_a_class_field_path_keeps_the_any_dead_field_fallback() {
    // Real place with an enum payload / `Some` / array element projection: field_key returns None.
    assert_eq!(cx.field_key(&no_path_place), None, "non-class-field path has no key");
    let mut st = s();
    st.bufs.mark_dead(BufKey::Field { base: Local(77), class: 0, path: 0, nested: false });
    assert!(cx.is_dead(&st, &no_path_place));
    let mut st = s();
    st.bufs.mark_fields_dead();
    assert!(cx.is_dead(&st, &no_path_place));
    let mut st = s();
    st.bufs.mark_dead(BufKey::Site(1));
    assert!(!cx.is_dead(&st, &no_path_place), "a site-wide mark does not touch fields");
}
```

Also add a MIR/state test for the alias shape if source cannot reach the gate stage: `a_grow_through_a_nested_holder_alias_rejects_the_alias_read` — a well-typed executable MIR program (built from parsed body, statements edited/constructed) where a grow through `c.buf`/`this.child.buf` consumes Child.buf and a subsequent read through the other access path is rejected by `verify_executable_with` with the T1 relocated finding and by `emit_module_from` as `invalid MIR`; record evidence class `MIR`/`EMIT`.

**Step 2: Run RED.**

```bash
nice -n 19 cargo test -j1 --features codegen --test executable_gate a_nested_field_projection_is_not_dead_when_only_an_unrelated_field_was_relocated -- --test-threads=1
nice -n 19 cargo test -j1 --features codegen --lib a_nested_field_path_key_is_exact_for_bookkeeping_and_terminal_for_aliasing -- --test-threads=1
```

Expected: executable_gate test FAILS with the #449 probe T1 relocated finding (single-step cap returns None → some_field_dead); unit test fails (nested `field_key` None under Task 4 cap).

**Step 3: Implement (GREEN).** In `Ctx::field_key` remove `if !path_sig.is_empty() { return None; }`; the loop already pushes `(class_slot, field_index)` for every step, increments `steps`, sets `terminal = Some((class_id, *i))` each step so the alias class is the **last** (declaring) class and index, and updates `ty` through the field type so multi-step prefixes resolve; `nested = steps > 1`. `revive_key` keeps refusing `nested: true`. Update `is_dead` docs (:1931-1934): no class-field path ⇒ `some_field_dead()`.

**Step 4: Run GREEN + regressions.**

```bash
nice -n 19 cargo test -j1 --features codegen --test executable_gate -- --test-threads=1 > /tmp/b440-t5-gate.log 2>&1; echo "gate=$?"
nice -n 19 cargo test -j1 --features codegen --lib mir::lease -- --test-threads=1 > /tmp/b440-t5-lease.log 2>&1; echo "lease=$?"
```

Expected PASS; only case 5 positive and the recast nested tests changed; all pre-existing negatives unchanged.

**Step 5: Mutations.**
- C5-M1: restore the single-step cap → case 5 LL positive fails (T1 finding).
- C5-M2: set `terminal = Some((class_id, *i))` only for the first step (alias class from root class) → `a_nested_field_path_key_is_exact_for_bookkeeping_and_terminal_for_aliasing` fails (`k_child.class != k_direct.class`) and/or alias cross-dead tests fail.
- C5-M3: `is_dead` non-local always returns `some_field_dead()` → case 5 LL positive fails (rejected).
- C5-M4: `is_dead` `None` path returns `false` → `a_projection_without_a_class_field_path_keeps_the_any_dead_field_fallback` fails.
- C5-M5: truncate exact path to the last step (clear `path_sig` each step) → `a_nested_field_path_key_is_exact_for_bookkeeping_and_terminal_for_aliasing` fails on `k_child.path != k_direct.path`; also exact-path distinctions for `k_child` vs `k_other` fail. (Nested revival is never permitted; C4-M7 covers the revived-precedence/nested-revive mutant.)

**Step 6: Commit** `fix: executable-gate precision case 5 — nested field-path keys with terminal alias class (#440)`.

## Task 6: Emission/CLI harness for every repaired case and negative

> **As implemented (supersedes the example assertions below):** every case gets in-process production verification and LLVM emission. The public `bork build` half applies only to fixtures without `unsafe`; cases 3-5 contain `unsafe`, so their CLI half asserts the frontend rejection (`` `unsafe` is only allowed in the prelude``), not an `invalid MIR` diagnostic or a successful build. The public unsafe policy is unchanged. See `tests/executable_gate_emission.rs` (`assert_cli`).

**Objective:** For every repaired source case require production executable verification (`build_program` production MIR + `verify_executable_with` zero findings), actual LLVM emission (`emit_module_from` Ok), and public `bork build` success; for every new negative require the intended named verifier finding, `emit_module_from` error containing `invalid MIR`, and public CLI build failing with `invalid MIR`.

**Files:**
- Create: `tests/executable_gate_emission.rs` (`#![cfg(feature = "codegen")]`)
- Create: `tests/common/gate_fixtures.rs`; Modify `tests/common/mod.rs` (`pub mod gate_fixtures;`), `tests/executable_gate.rs` (`mod common;` and use fixtures)

**Step 1:** Move/create the fixture builders in `tests/common/gate_fixtures.rs` (positives: `case1_pure_call`, `case2_loop_site`, `case3_wrapper`, `case4_other_class`, `case4_other_class_read`, `case5_nested`; negatives: `case1_argument_write`, `case1_argument_write_callee_only`, `case1_fresh_write`, `case1_fresh_write_callee_only`, `case1_wrapper_argument_write`, `case2_after_loop`, `case3_mutual_recursion`, `case3_mixed_returns`, `case3_conflicting_owners`, `case4_same_class_alias`; plus any MIR-level negative bodies declared as `MIR` evidence). Both test files include `mod common;` (existing `tests/common/mod.rs` already carries `#![allow(dead_code)]`).

**Step 2:** In `tests/executable_gate_emission.rs` implement `run_case(source) -> Outcome { findings, emit, build_status, build_stderr }`:

```rust
#![cfg(feature = "codegen")]
mod common;
use bork::codegen::llvm::emit_module_from;
use bork::frontend::check_allowing_unsafe;
use bork::mir::build::build_program;
use bork::mir::safepoint::verify_executable_with;
use bork::mir::Summaries;
use inkwell::context::Context;
use std::process::Command;

struct Outcome { findings: Vec<String>, emit: Result<(), String>, status: Option<i32>, stderr: String }

fn run_case(source: &str) -> Outcome {
    let mut checked = check_allowing_unsafe(source);
    assert!(checked.is_ok(), "frontend rejected fixture: {:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.as_ref().unwrap(), checked.report.as_ref().unwrap());
    let mut tcx = checked.tcx.clone();
    let mono = bork::mono::monomorphize(hir, &mut tcx, report).expect("monomorphization succeeds explicitly");
    let bodies = build_program(&mono, &tcx).expect("production executable MIR builds");
    let sums = Summaries::of(&bodies, &tcx);
    let findings: Vec<String> = bodies.iter().flat_map(|b| verify_executable_with(b, &tcx, &sums).into_iter().map(move |e| format!("fn {}: {e}", b.name))).collect();
    let ctx = Context::create();
    let emit = emit_module_from(&ctx, &mono, &tcx, None, bodies.into_iter().map(Ok).collect()).map(|_| ()).map_err(|d| d.message);
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("b440-emission-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (src, bin) = (dir.join("case.bork"), dir.join("case.bin"));
    std::fs::write(&src, source).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bork")).args(["build", "-o"]).arg(&bin).arg(&src).output().expect("run bork build");
    Outcome { findings, emit, status: out.status.code(), stderr: String::from_utf8_lossy(&out.stderr).into_owned() }
}

fn assert_emits(source: &str) {
    let o = run_case(source);
    assert!(o.findings.is_empty(), "expected zero findings: {:?}", o.findings);
    assert!(o.emit.is_ok(), "expected LLVM emission Ok: {:?}", o.emit);
    assert_eq!(o.status, Some(0), "public bork build failed: {}", o.stderr);
}

fn assert_rejected_and_not_emitted(source: &str, needle: &str) {
    let o = run_case(source);
    assert!(o.findings.iter().any(|m| m.contains(needle)), "expected finding {needle:?}: {:?}", o.findings);
    let err = o.emit.expect_err("emission must reject the negative");
    assert!(err.contains("invalid MIR") && err.contains(needle), "emission error must name `invalid MIR` and the finding: {err}");
    assert_ne!(o.status, Some(0), "public bork build must fail");
    assert!(o.stderr.contains("invalid MIR"), "CLI stderr must report invalid MIR: {}", o.stderr);
}
```

Then one positive test per repaired case (`case1_pure_call_emits`, `case2_loop_site_emits`, `case3_wrapper_emits`, `case4_other_class_emits`, `case4_other_class_read_emits`, `case5_nested_emits`) calling `assert_emits(&gate_fixtures::…)`, and one negative test per named negative calling `assert_rejected_and_not_emitted(&gate_fixtures::…, "Conf: Create" | NO_OWNER | T1 needle)`; for MIR-level negatives (if any) build the `Body` directly (`build_program` then edit/attach), run `verify_executable_with` for the named finding and `emit_module_from` for `invalid MIR`, and record the evidence class as `MIR`/`EMIT`.

**Step 3:** Run:

```bash
nice -n 19 cargo test -j1 --features codegen --test executable_gate_emission -- --test-threads=1 > /tmp/b440-t6-emission.log 2>&1; echo "emission=$?"
```

Expected: all positive tests pass (zero findings + emit + CLI), all negative tests pass (named finding + `invalid MIR` + CLI failure). On the base branch the five positives fail in the verifier (the #449 rejections) and emission (`invalid MIR`) as recorded; no test is vacuous (findings/errors asserted by substring).

**Step 4: Commit** `test: production emission and CLI evidence for #440 cases (#440)`.

## Task 7: Mandatory final validation, mutation rerun, evidence, RFC, PR

**Objective:** Prove the five flips, no negative regressions, complete historical #439 + new mutation kills, production emission for every case, and mandatory full-suite validation.

**Files:**
- Create: `docs/superpowers/plans/2026-12-14-440-evidence.md`
- Modify: `docs/rfcs/0008-adaptive-references.md` (:692 and :869 `#440` sentences)
- No compiler/MIR/codegen fixture changes expected.

**Step 1: Diff audit.** `git diff --stat origin/main` must show only `src/mir/lease.rs`, `src/mir/lease/storage.rs`, `src/mir/lease/buf_tests.rs`, `src/mir/lease/storage_laws.rs`, `src/mir/lease/storage_model.rs`, `tests/executable_gate.rs`, `tests/executable_gate_emission.rs`, `tests/common/mod.rs`, `tests/common/gate_fixtures.rs`, the plan/evidence files, and the RFC. Any change in `src/mir/verify.rs`, `src/mir/safepoint.rs`, `src/mir/build/**`, `src/mir/plan.rs`, `src/codegen/**`, `crates/**` is out of scope — stop and justify each hunk.

**Step 2: Mandatory validation (sequential, throttled, logged; every command's exit code and `test result: ok. N passed` recorded; `BORK_BLESS` unset).** The 198-configuration public AdaptiveRef matrix is **mandatory**, not optional.

```bash
export LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu
export LLVM_SYS_231_PREFIX=/home/enrju/llvm23-prefix/usr/lib/llvm-23
unset BORK_BLESS
# Full workspace, with and without codegen.
nice -n 19 cargo test -j1 --features codegen --workspace -- --test-threads=1 > /tmp/b440-final-workspace-codegen.log 2>&1; echo "workspace-codegen=$?"
nice -n 19 cargo test -j1 --workspace -- --test-threads=1 > /tmp/b440-final-workspace-nocodegen.log 2>&1; echo "workspace-nocodegen=$?"
# Key targets with their own counts (same commands as the evidence table).
for t in executable_gate executable_gate_emission mir_build safepoint_gate generated_safepoint adaptive_publication adaptive_analyses adaptive_timing adaptive_mutations adaptive_shapes programs; do
  nice -n 19 cargo test -j1 --features codegen --test "$t" -- --test-threads=1 > "/tmp/b440-final-$t.log" 2>&1; echo "$t=$?"
done
# Legacy equivalence prints: `corpus equivalence (debug=false|true): N programs compared, ... expected aborts`; run both tests (already in programs target) and record the printed counts; N must equal the recorded legacy path set in tests/legacy_build_corpus.txt.
# 198-configuration public AdaptiveRef matrix — MANDATORY, with durable report.
BORK_ADAPTIVE_MATRIX_REPORT=/tmp/b440-adaptive-matrix-report.md BORK_ADAPTIVE_MATRIX_SHA=$(git rev-parse HEAD) \
  nice -n 19 cargo test -j1 --features codegen --test adaptive_refs adaptive_fixtures_match_their_rows_in_every_configuration -- --test-threads=1 --nocapture > /tmp/b440-final-matrix.log 2>&1; echo "matrix=$?"
# Full adaptive_refs target (all tests, public CLI build of every fixture, retired-sample guard).
nice -n 19 cargo test -j1 --features codegen --test adaptive_refs -- --test-threads=1 > /tmp/b440-final-adaptive-refs.log 2>&1; echo "adaptive_refs=$?"
# Every golden target, no re-blessing.
for t in arena_report_golden hir_adaptive_refs_golden hir_types_golden hover_golden memory_plan_golden mir_golden mir_layout_golden mono_instances_golden; do
  nice -n 19 cargo test -j1 --features codegen --test "$t" -- --test-threads=1 > "/tmp/b440-final-$t.log" 2>&1; echo "$t=$?"
done
```

Expected: every command exit 0; workspace codegen and no-codegen both zero failed; matrix report exists with `198 unique configurations` and every row matched; `adaptive_refs` 33 fixtures × 2 runtimes × 3 collector configs = 198 unique keys passed; legacy equivalence prints the same recorded N and expected aborts (release and debug); `executable_gate` count = baseline 27 with 3 renamed/flipped + added tests (record exact list); `executable_gate_emission` all green; `mir_build` corpus verifies all 517 builds; all golden targets byte-identical (no re-bless); `adaptive_timing`/`adaptive_mutations` green. If any target shows a new rejection, golden diff, or count mismatch outside the recorded test-change register: **stop** — soundness/precision regression, not a test to update.

**Step 3: Execute the complete mutation catalog and record observed results.** Every row: apply one sabotage, compile (`cargo test --no-run` or the target compile), run the named test(s), record that the failure is the intended assertion (exact excerpt), revert (`git checkout -- <file>`). Surviving mutants get a dedicated minimal test before closing the task (as #439 did); never delete a row.

| ID | Mutation (one edit, compileable) | Killed by (intended test; record actual) |
|---|---|---|
| H-439-1 | `single_fresh`/`publishable`: ignore `published` | `buf_tests::only_a_recorded_unpublished_allocation_is_published_into_a_field`, `executable_gate::one_result_stored_into_two_objects_is_a_second_publication` |
| H-439-2 | `single_fresh`/`publishable`: ignore `name_dead`/`dead` | `buf_tests::a_returned_buffer_is_owned_only_when...`, `executable_gate::a_returned_buffer_that_a_grow_relocated_is_not_a_fresh_buffer` |
| H-439-3 | `storage.rs`: field branches never match in `key_dead`/`may_alias` | `storage_laws::a_field_is_consumed_under_every_base_and_only_by_its_index`, model C3, new alias-class law tests |
| H-439-4 | `returned_buf_owner`: accept any `Own` (not only `Own::Param`) | `buf_tests::a_returned_buffer_is_owned_only_when...` |
| H-439-5 | `buf_summary`: skip `buf_leaves` | `executable_gate::a_buffer_handed_to_another_function_before_it_is_returned_has_no_summary` |
| H-439-6 | `Summaries::of`: allow duplicate body names | `buf_tests::a_name_that_two_bodies_share_gets_no_summary` |
| H-439-7 (= C3-M1) | `Summaries::of`: pass `&Summaries::default()` to `buf_summary` | `executable_gate::a_summary_through_a_wrapper_is_transitive` |
| H-439-8 | call result buffer key: `BufKey::Site(TERM_SITE)` without `bi` | `executable_gate::every_call_is_a_new_allocation` |
| H-439-9 | `field_store`: raw `st.f` instead of `owner_fact` | `buf_tests::a_holder_known_only_by_its_result_sink_is_not_the_owner_of_what_is_stored_in_it` |
| H-439-10 | `ident`/`target_pairs`: ignore arena re-creation (`Old`) | `buf_tests::a_call_result_takes_the_owner_of_the_current_instance_of_the_argument_arena_only`, `re_creating_an_arena_drops_the_owner_of_the_buffers_of_the_earlier_instance` |
| H-439-11 (= C2-M4) | `site_of` pts fallback: ignore `repeated` | `lease.rs::tests::a_site_that_may_run_twice_names_no_single_object`, `invalidated_identity_is_not_reconstructed_from_pts_or_reference_ops` |
| H-439-12 (= C1-M2) | `block`: keep `fo` over every call (`preserves_field_owners` always true) | `executable_gate::a_call_that_writes_a_field_of_an_object_reachable_from_its_argument_drops_every_field_owner_fact`, fresh-object policy negative |
| H-439-13 | `fo_write`: skip the class/field retain | `lease.rs::tests::a_write_drops_only_the_field_owner_facts_it_may_reach`, `executable_gate::two_parents_in_one_arena_do_not_share_a_field_owner` |
| H-439-14 | `join`: union `fo` instead of `agree` | `lease.rs::tests::a_join_keeps_only_the_object_facts_both_paths_agree_on` |
| H-439-15 | `site_of`: ignore `oid` / collapse identity to `None` | `executable_gate::a_class_field_read_through_an_observed_ref_keeps_the_owner_it_was_stored_with` + case 1/2 positives |
| H-439-16 | `field_owner_fact`: skip `pv_consistent` | `lease.rs::tests::the_field_owner_is_judged_against_the_pointer_provenance_like_any_owner` |
| C1-M1 | `block`: clear `st.fo` unconditionally | `executable_gate::a_call_that_writes_no_class_field_keeps_every_field_owner_fact` |
| C1-M2 (= H-439-12) | `preserves_field_owners` always true | argument-reachable + fresh-object policy negatives |
| C1-M3 | classifier returns true for every statement (skip allowlist) | argument-reachable negative |
| C1-M4 | call purity ignores callee summary | wrapper negative |
| C1-M5 | allow projected `Assign`/drop belt | argument-reachable negative (or recorded replacement if equivalent) |
| C2-M1 | `Alloc` arm: omit `g.oid = Some(site)` | case 2 LL positive |
| C2-M2 | `Alloc` block: omit `st.oid.retain` | `an_allocation_names_the_newest_instance_and_a_second_allocation_clears_older_local_copies`, `a_reallocation_clears_identity_derived_through_create_clone_rehome_and_observe` |
| C2-M3 | `site_of`: gate `oid` by `!repeated` | case 2 LL positive |
| C2-M4 (= H-439-11) | `site_of`: drop `!repeated` from pts fallback | `a_site_that_may_run_twice_names_no_single_object`, reconstruction test |
| C2-M5 | `join`: union `oid` instead of `agree` | `a_join_keeps_only_the_object_facts_both_paths_agree_on`, `identity_is_agreed_at_joins_never_unioned` |
| C3-M1 (= H-439-7) | non-transitive `buf_summary` call | `a_summary_through_a_wrapper_is_transitive` |
| C3-M2 | `buf_summary`: accept first proven return (acyclic mixed; fixture returns `h.fresh(2)` vs `bufEmpty()`; unit asserts `!buf_leaves` and no `run` findings so the all-return ownership check decides) | `a_multi_return_body_with_one_unproven_return_has_no_summary` |
| C3-M3 | `buf_summary`: accept first return owner without equality (acyclic conflicting) | `a_multi_return_body_with_different_parameter_owners_has_no_summary` |
| C3-M4 | process SCCs callers-first | `summaries_bottom_out_through_multiple_wrappers_and_permuted_arguments` / three-level chain |
| C4-M1 | alias class drops declaring class (field index only) | both case 4 positives |
| C4-M2 | `may_alias`/`key_dead` compare exact `path` not alias `class` | direct-vs-nested, different-nested-paths, holder-alias negatives |
| C4-M3 | `key_dead` Field always false | `storage_laws::a_field_is_consumed_under_every_base_and_only_by_its_index` |
| C4-M4 | `may_alias` all Field keys alias | direct `may_alias` laws, transfer-level local-buffer alias test, both case 4 positives |
| C4-M5 | `revive`/`revived` by alias class instead of exact place key | `a_store_revives_only_its_exact_single_step_place`, `revived_intersection_is_exact`, existing `a_store_into_a_field_makes_exactly_that_field_live_again_after_an_unrecorded_relocation` |
| C4-M6 | drop `invalidate_revived_fields()` calls from `stmt`/`block` (stale revival across prefix/holder/alias/call) | `prefix_replacement_invalidates_revived_field`, `alias_mediated_holder_write_invalidates_revived_field`, `call_mediated_replacement_invalidates_revived_field` |
| C4-M7 | explicit dead mark loses to `revived` (`if revived.contains(k) { return false; }` before the dead check) and/or nested keys allowed into `revived` | `explicit_relocation_mark_overrides_a_revived_exact_key`, `nested_field_store_never_revives` |
| C5-M1 | `field_key`: single-step cap | case 5 LL positive |
| C5-M2 | alias class from root class instead of terminal declaring class | `a_nested_field_path_key_is_exact_for_bookkeeping_and_terminal_for_aliasing` |
| C5-M3 | `is_dead`: non-local always `some_field_dead()` | case 5 LL positive |
| C5-M4 | `is_dead`: `None` path returns false | fallback test |
| C5-M5 | exact path truncated to last step | `a_nested_field_path_key_is_exact_for_bookkeeping_and_terminal_for_aliasing` (path inequality + exact revival) |

**Step 4: Evidence file `docs/superpowers/plans/2026-12-14-440-evidence.md`.** Record: tested SHA (`git rev-parse HEAD`), clean tree check, environment; per-case acceptance map with evidence class per row (`LL`, `EMIT`, `MIR`, `STATE`/`MODEL`, `MUT`) including production emission/CLI verdicts for all five positives and every negative (named finding + `invalid MIR` + CLI stderr); exact command lines, exit codes and `test result: ok. N passed` counts for Task 7 Step 2 (workspace with/without codegen, all golden targets, legacy equivalence printed N/expected aborts, matrix report path + 198-config line, adaptive timing/mutations, mir_build 517); mutation table with observed killed-by test + failing assertion excerpt (including C4-M6/C4-M7 stale-revival/precedence kills); test-change register; unchanged negative verdicts list (compare `assert_rejected` list diff against baseline log); revival/alias/model test evidence; `## Not claimed`.

**Step 5: RFC update.** In `docs/rfcs/0008-adaptive-references.md` at :692 and :869 replace the `#440` limitation sentences with: all five cases are fixed with evidence `docs/superpowers/plans/2026-12-14-440-evidence.md` and per-case paired controls; describe the revised representation (field storage alias class = terminal declaring monomorphized class + field index; exact path only bookkeeping; effect summary is fail-closed allowlist per callee; oid must-fact invariant) and keep remaining conservative limits explicit: effect summary is per-callee (writes to any class field of any object, including fresh callee-owned objects, drop caller `fo`; unknown/external/closure/duplicate/recursive callees impure; no per-argument precision); same terminal class/index fields across different objects/paths always conservatively alias (no object-sensitive analysis); summaries exclude recursive/duplicate/unknown callees; enum/`Some`/array projections use `some_field_dead` fallback; no universal verifier completeness or performance claim. Do not edit historical evidence files (#448/#449/#450).

**Step 6: PR (only after owner go-ahead).** Commit docs/evidence; push; open **draft** PR `fix: executable-gate precision for calls, loop sites and buffer summaries (#440)` referencing `Part of #440` (no `Closes #440` until owner accepts evidence). PR body: revision-2 summary, per-case acceptance table with evidence classes, emitted/CLI evidence, full mutation table (historical #439 + new, observed kills), test-change register, exact validation commands/exit codes/counts, Not claimed. Reply to every review thread per `AGENTS.md` after each push; check CI against current head SHA; whole `--lib --features codegen` and workspace validation before pushing. No agent-initiated issue comments/ticks/closes.

## Not claimed

- No runtime, collector, planner, MIR builder, structural verifier, safepoint placement, codegen or public language/capability change; `verify_executable_with` remains the emission gate; no future AdaptiveRef-to-Weak optimization; #426 stays open for unrelated items.
- Case 1: effect summary is one fail-closed boolean per unique, acyclic, named callee. A callee is non-preserving if it contains any operation outside the audited allowlist (including `CopyInto`/`Promote`, `Rvalue::Closure`, `SlotStore`/`SlotTake`/`SlotDrop`/`BufGrow`/`SegGrow`, any projected `Def`/`Consume`/`Op(Move(non-bare))`, projected `RefOp::Store`/`Drop`, non-bare intrinsic/RefOp operands, or a call with projected destination/non-preserving args) even when the write targets a fresh callee-owned object (policy negative kept explicit); unknown/external/duplicate/recursive/closure callees are non-preserving; no per-argument/per-object reach precision; `RegionExit`/drop registration preservation rests on the written audit (callee-owned regions only, no user destructors), not on a runtime proof.
- Case 2: identity is the newest instance of the site on a path; `oid` is dropped at joins unless both paths agree; objects at the same site remain indistinguishable once an alias crosses a join or the loop exit; invalidated identity cannot be reconstructed through `pts` fallback (repeated guard) or `Create`/`Clone`/`Rehome`/`Observe` (they only copy/query current `oid`); no explicit loop-header token; arena identity/provenance/object identity stay distinct fields.
- Case 3: summaries cover unique-named, acyclic bodies only; recursive SCCs, duplicate names, unknown/external callees and closure calls stay unknown; ownership is an argument index in the callee's arena; no `RetOrigin` or closure summaries; `--emit-mir`/codegen consume the same `Summaries::of`.
- Cases 4-5: field storage alias classes are `(terminal declaring monomorphized class, terminal field index)`; any two access paths/bases sharing a terminal field class+index conservatively alias; different terminal classes/indices are proven disjoint; exact full paths + base are used only for `revived`/`forget` bookkeeping; explicit relocation `dead` marks always override `revived`; **`revived` is restricted to single-step places and is invalidated on projected writes, local defs/consumes, non-preserving/closure calls and relocations**; nested-path revival is deferred outside #440 (requires object-sensitive holder-stability analysis), so nested places stay dead under `any_field_dead`; enum payload/`Some`/array element/unknown-class projections keep the `some_field_dead()` fallback; holder replacement/alias/call/join invalidation is covered by transfer-level tests; no source-level paired negative for growing through a nested place is claimed (owner proof rejects earlier) — MIR/state/model regressions carry that obligation; no general object-sensitive alias analysis introduced; the storage model remains one-class and uses field index as alias class (fields stay distinct).
- Validation claims are limited to recorded revisions/commands/counts in the evidence file; no universal verifier completeness, no performance claim, no golden re-blessing; #440 remains open until owner acceptance of the evidence.
