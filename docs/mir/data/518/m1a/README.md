# #518 M1a: a new handle looks each arena up once

    KEEP proposed. `create_in`: seven lookups -> two, five to six borrows of `RUNTIME` -> one
    TIME against bb07167: 0.65-0.94 in ten cells, all PASS; four of them again over 21 code placements, all PASS
    `arena_baseline`: UNRESOLVED (1.004, 0.951-1.060), as in M0. PGO: NOT VALIDATED, the stored profile is stale for this runtime

Archive of `build.rs`, layout `none`, one Zen 5. Gates and method are those of `../m0/GATES.md`, unchanged. Data: `tables.md`, `*.jsonl.gz`, `MANIFEST.txt`, `campaign.sh`.

## What changed

`refs::create_in` called five functions that each looked up the source, the target or both. `arena::create_lease` does the same steps in the same order in one borrow.
The target is looked up again only after a step that needs the whole table: more than one level of parents to walk, a scoped target, or the edge that opens the gate (once per domain).

| | lookups before | now |
|---|---|---|
| counted handle between two dynamic arenas | 7 | 2 |
| weak handle | 6 | 2 |
| owner == target | 2 | 1 |
| counted handle of a lexical owner n levels below the target | 8 + 2n | 2 if n = 1, else 2 + n |

The debug runtime runs the same code, so the ledger, the audit and the oracles check it. M0 could not say that of its variant.

## Order, aliasing, reentrancy

- **Order.** Source alive, target alive, I5' of an adaptive target, kind, L0/I1/I5', the gate, Conf, the count. The same messages fail first as before; a failed call changes no count and leaves no borrow behind. The epoch stays as conservative as it was: it moves once a lease of an owner in D is attributed, before the handle is stored anywhere, and also if Conf or the count then refuses the lease.
- **Aliasing.** Owner == target is decided before the target is looked up, so there is never a second access to the same control. An adaptive target is still checked (I5').
- **No reference is held** over anything that can move the table: the owner's facts are copied out, and the target's is taken again after each step that borrows the table.
- **Reentrancy.** Nothing in the borrow calls glue, destructors or generated code. Drop glue runs without a borrow, as before, and may make handles; an arena that is being destroyed is refused on either side.
- **E3 (Policy T).** The work the gate seeds is now published by `open_gate` itself, in the same borrow, for handles and roots alike. The publication after every other attribution is gone, because it had nothing to write: the inputs of `bork_gc_pending` are the configuration, the gate, the queued work of the policy and the pressure, and an attribution changes none of them. `note_rc` moves the certificate only; it queues no work and does not touch `pressure_due`.
  The invariant is written at `collector::sync_pending_of` with every place that publishes, and the debug runtime asserts it before every attribution. Before that, a throwaway check had found no difference at 1.2 million handles and 248 roots of the unit tests.
  One difference remains inside a collection: a drop that makes a handle no longer lowers the flag early. The collection publishes at its end as before, and a poll before that is turned away.

No `unsafe`, no change of the ABI (the same 68 exported functions), of `ArenaControl` or of a default.

## Tests

| suite | result |
|---|---|
| runtime, ordinary and release | 398 + 15 pass in each |
| runtime with the ledger (audit, oracle, registry, diagnostics) | 462 + 25 pass |
| programs through `bork build`: `trigger_safepoint`, `adaptive_publication`, `adaptive_refs`, `adaptive_analyses`, `adaptive_shapes`, `adaptive_storage_calls`, `adaptive_timing`, `store_registration`, `generated_safepoint`, `clone_ownership`, `debug_build`, `pgo_profile`, and the corpus of `programs` with `BORK_LEASE_AUDIT`, also EAGER | 186 pass, 0 fail; after the review the 142 of them that use the debug runtime again, with the assertion of the publication: all pass |
| left to CI: goldens, `mir_*`, `parser`, `layout`, `executable_gate*`, the rest of the workspace | not run here |
| mutations (`mutations.txt`) | 27 of 27 caught: 3 of performance, 24 of correctness |

New in `arena/create_tests.rs`:

- Exact lookup counts per case.
- A model of the rules that knows only modes, parents and ages: 300 random sets of arenas under `off` and `rc`, with dead and unknown arenas and every fourth handle from an arena to itself. It predicts the kind or the first failing check and **a part of the state** (`Shot`): strong and weak counts, the bound on internal leases, the gate, the backward edges, the last edge, the epoch, the pending flag, and the ledger's counts by class.
  It does not watch the certificate, the owner hint, D and the candidates, the trigger's counters or the debug registry; those have tests of their own.
- The first backward edge with no E1 or E2 event, as a handle and as a hidden root, under all four policies with and without EAGER: the flag rises for Policy T and for EAGER, and for nothing else.
- Handles made by drop glue. And in `tests/lease_audit.rs`, a handle that escapes its scope under the audit.

On the runtime of bb07167 the same tests pass, except the lookup counts.
In the debug runtime the model skips dead, unknown and root targets, and the test of drop glue skips the dying *target* (not the dying owner), because the check of the object comes first there.

## Result

| cell | hashes per iteration | time, 30 rounds | time, 21 placements |
|---|---|---|---|
| `op_ref_update` off | 38 -> 26 | 0.814 (0.792-0.834) | 0.807 (0.802-0.812) |
| `op_ref_update` rc | 54 -> 42 | 0.854 (0.840-0.865) | 0.851 (0.843-0.859) |
| `op_ref_pregate` off | 61 -> 29 | 0.648 (0.636-0.660) | - |
| `op_ref_pop` off | 125 -> 83 | 0.847 (0.822-0.873) | - |
| `op_ref_pop` rc | 125 -> 83 | 0.811 (0.788-0.836) | 0.800 (0.795-0.805) |
| `adaptive_churn` off | 78 -> 50 | 0.884 (0.860-0.908) | - |
| `adaptive_churn` rc | 123 -> 95 | 0.870 (0.852-0.888) | 0.880 (0.873-0.885) |
| `adaptive_churn_noalloc` rc | 140 -> 106 | 0.879 (0.861-0.897) | - |
| `http_cycle_dynamic` rc | 18,827 -> 18,778 | 0.940 (0.907-0.969) | - |
| `http_cycle_lexical` rc | 251 -> 202 | 0.895 (0.887-0.902) | - |

- `http_cycle_dynamic` spends its time in the analysis; its cycles fell by 2.5% only, and its wall time is noisy (25% spread). Read it as "no regression", not as 6%.
- Peak RSS within -132 and +128 KB. A program's `.text` is 3 KB smaller.
- The comparison ran twice, on the archive before the last simplification and on the one after it; the table shows the second. The first gave the same verdicts.
- After the review only tests, comments and assertions of the debug runtime were added. Three linked programs have the same instructions as the measured archive (addresses left out), so nothing was measured again.
- Final qualification of `arena_baseline` is deferred to #503 by the owner; it stays UNRESOLVED here. PGO stays NOT VALIDATED until its own qualification.
- Not measured: the other policies and K/WORK, `vec`, `phased`, `fanout` (counts only), pauses, the `paged` allocator, another processor. The full campaign is #503.
