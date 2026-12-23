# #512: a cached owner as a starting point of the batch propagation (M0 + M1)

Research only. No runtime, compiler or RFC change; `experiment.patch` is throwaway and must not be merged.

**Recommendation: CONTINUE with variant A, "one hint per domain, validated by reading" (`a1k`).** It removes the quadratic *construction* of a graph
held by a `Vec` in a dynamic arena. It does **not** remove the quadratic cost of later *changes to old elements* (§5, `relink_old`).

## 1. Result

`vec_obj` is the program of the issue, `link_after` the same with `p.back = cur` after the push. N=3000, K=1/WORK=0, work = members + edges, the
unavoidable final teardown included.

| program, policy | #511 (baseline) | `a0` | `a1k` | reduction by `a1k` |
|---|---|---|---|---|
| vec_obj, rc | 3000 analyses, 13,516,491 | 2, 17,996 | 2, 17,996 | 751x |
| vec_obj, rc-hybrid | 4499, 22.52 M | 2, 17,996 | 2, 17,996 | 1251x |
| link_after, rc | 3000, 13,516,491 | 3000, no gain | 2, 17,996 | 751x |
| link_after, rc-hybrid | 4499, 22.52 M | 4499, no gain | 2, 17,996 | 1251x |

Hint checks for `vec_obj` cost 5,996 units (2 per generation) on top. With slots and every pruning unit counted, the reduction is still above 500x (rc).
The gate (10x, both policies) is met. Work is linear up to N=100,000 (599,996), both policies, both K/WORK (`scale.txt.gz`).

All cells: `tables.md`. Every cell agrees with the baseline in program output, arenas destroyed, and the hash of (poll number, sorted ids) over all
collections that destroyed something: 3040 + 152 cells at N=1000/3000 and 684 at N=100.

## 2. The idea that made it cheap: a hint needs no invalidation

A hint `v -> (owner u, slot s)` is only a guess where to look. At the safepoint it becomes a proof only if

1. `u` is `Alive` and in D, and proven live (Lemma W, or already in the proven prefix P of #511);
2. an entry in `u`'s drop registry *covers* `s`: a `RefSlot` at that address, or a `BufRefs` whose `[ptr, ptr + cap)` contains it, aligned;
3. the slot now holds a counted handle on `v`.

Then `u -> v` is an edge the trace would report now. This is one step of Lemma B with the entry found directly rather than by scanning the owner.
A stale hint cannot lie, it can only miss. So nothing on the drop, move, release, growth or destruction paths has to know about hints.

Rules compared on the same runs (`ok`/`lost`/`bad` in the raw rows; `bad` = accepted although the exact graph has no such edge):

| validity | hooks | outcome |
|---|---|---|
| read the covered slot | none | bad = 0; the only losses are slots outgrown by a growth, and an exhausted budget |
| invalidate by slot address | drop, move, overwrite, glue, growth | bad = 0, but only because growth invalidates by owner; without that the oracle aborts (`MUT-nogrow`) |
| invalidate by target | drop, move, overwrite, glue | **no gain at all**: dropping the local `cur` kills `holder -> cur`, the case §11 of the plan warned about |

`last_edge` keeps its meaning (Lemma K) and is not changed. It is a valid *source* of hints under the reading rule, although it does not prove that its edge exists.

## 3. Variants

- **a0**, `last_edge` as it is: no new state and no hot-path work. Passes the gate, but depends on statement order: in `link_after` the last store names
  `prev`, which only `cur` holds. An unbounded last-writer map (`d`) fails there too, so the cause is the replacement rule, not the capacity.
- **a1k**, one separate hint with one rule: *a new store on the same target does not replace a hint with an older owner* (smaller `ArenaId`). Containers are
  usually older than the nodes that link to each other. A hint whose slot fails the check is dropped; the prototype does not drop one whose
  *owner is gone*, which then keeps blocking newer hints for that target (a lost gain, not an error; the implementation should drop it too). The rule is a heuristic, and correctness does not depend on it.
- **b+**, a hint per queued candidate, copied at E1: equal to A in the build shapes at 1/0. Better at 256/64 when elements are not linked (`many` 521 -> 1,
  `independent` 227 -> 0, `replace` 458 -> 0). Costs a compare at every E1 and up to 16 bytes x 1024 candidates.
- **c256+/c1024+**, direct-mapped: also `pop` (3001 -> 1). Old elements are evicted once the container outgrows the table (`relink_old` 8998 -> 5146). 6-24 KiB
  per domain at 24 bytes per entry, a cache line touched per store.
- **d+**, unbounded, diagnostic: the only one that solves everything (`relink_old` 8998 -> 1). One map entry per arena; excluded by the scope.
- Following growth (same index in a newer buffer of the owner) matters for C and D only; `a1k` gives the same analysis counts without it in all 76 cells.
- **Chain length**: a perfect hint of length 1 settles exactly as many generations as one of any length, in every program (`tables.md`, exact potential). A program
  that reaches a nested container holds its owner in a local, so the owner has a root of its own. Longer chains were accepted (up to 3 in unit tests, 2 in programs) but settled almost
  nothing extra. Recommended: one step.

## 4. Cost of `a1k`

Counts, not time. No timing claim is made.

- *Store of a counted handle with an owner in D*: compare the target, on a match compare the owner, else write three words next to `last_edge`, under the borrow
  already held. No lookup, no allocation.
- *Retain, release, move, drop, E1, E2, growth, destruction*: nothing.
- *Safepoint*: only with a candidate that is still unproven after #511. One lookup, one owner lookup, at most 32 registry entries, newest first. Observed at most 2 units
  per generation. `fanout`: 1 probe in the run; `phased`, `lexical_vec`, `churn_noalloc`, `ref_update`: 0.
- *`churn`* (all garbage) pays 2 units in each of 3000 generations and gains nothing.
- *Memory*: 24 bytes per domain (projected: owner, slot, target; the prototype's entry is 32 with its diagnostic flags). `ArenaControl` stays 64 bytes.
- *Budget*: hint units come out of what #511 left of `64 + 32 * N0`, so its bound per generation and per event stands. The scan must also be allowed to run when no candidate
  has a root of its own, which is the usual case here; the amortization of §9.7 already charges by `N0` and does not need such a root. In `nested_relink` 256/64 the propagation used up the
  shared budget and starved `d+`; for `a1k` trying the hint first would cost one lookup (a proposal, not measured).

## 5. What stays quadratic or unsolved

| program (rc, 1/0) | baseline | `a1k` | why |
|---|---|---|---|
| relink_old, nested_relink: change links between *old* elements | 67.5 M | 54.0 M | the candidate's last store was long ago; only `d+` knows it |
| pop, churn_read, nested | 3001-6001 analyses | about 3000 | same, or the last store was on another target; these batches are small, so the work is linear |
| 256/64, unlinked elements | 227-827 analyses | 227-827 | one hint per batch, and nothing links it to the rest |

An owner with more than 32 registry entries newer than the one that covers the slot is a miss and gets today's analysis; no program here reaches that cap.

A pruned generation takes no certificate, so a read-only phase after the build runs one analysis before certificates take over (`read_linked`, `nested_read`: 2-3 in total).

## 6. Audit of paths that change edges

`READ` = what `a1k` needs. `SLOT` = what a rule by invalidation would need. No path was found that breaks READ.

| operation | edges | owner known | target known | hint | SLOT needs | order against E1/E2 |
|---|---|---|---|---|---|---|
| `store` (`refs.rs`), new handle | + | yes | yes | recorded in `retain_lease` | - | before the old handle's and the incoming handle's E1 |
| `store`, overwritten handle | - | yes | yes | misses: content differs | slot match | before its E1 |
| create, clone, `rehome`, observe, raw retain | in flight: 0 | - | yes | none | - | no event |
| raw release, release of a temporary or observation | 0 | no | yes | stays valid, correctly | must not invalidate | E1 |
| `move_ref`, `move_out` | - | no | yes | misses: slot is `None` | slot match | no event; the later release is E1 |
| `bork_ref_drop`, `Enum` glue | - or 0 | no | yes | misses: slot is `None` | slot match | before E1 |
| `register_glue` `RefSlot`/`BufRefs` | + | yes | by trace | no hint unless stored | - | E2 publishes the owner |
| `register_glue` `Enum` | + | yes | by trace | stored payload: entry kind not read, a miss | - | E2 |
| strong roots, hidden roots | + | yes | yes | none: `StrongRoot` has no slot | - | E2 |
| `BufGrow` (register empty, memcpy, zero) | moved | yes | no | old slot is `None`: a miss, or follow the index | invalidate all hints of the owner | E2, no safepoint inside |
| `SegGrow` | 0 | yes | - | slots do not move | - | E2 |
| `destroy_control`, `destroy_set`, `run_drops` | all of the owner | yes | yes | owner not `Alive` or absent | slot match | leaves D before any drop |
| `bork_arena_reset`, `pop` | lexical only | - | - | such an owner is never recorded | - | - |
| memory reuse | - | - | - | only a covered address is read | a reused address may match: too strict only | - |
| parallel edges `u -> v` | multiplicity | | | the slot read is itself one lease | other slots do not match | - |
| candidate generations | 0 | | | one hint, no state per generation | - | - |

## 7. Proof sketch for `a1k`

**Hint.** `h = (u, s, v)`, no invariant at all: any value is allowed. This replaces "ValidWitness is maintained by induction" with "ValidWitness is established at use".

**Lemma H (reading a hint).** At a stable safepoint let `u ∈ D` be `Alive`, `e` an entry of `u`'s registry that covers `s`, and let `s` hold a counted handle on `v`. Then
`(u -> v) ∈ E`.
*Proof.* (a) *The read is defined.* Entries leave a registry only in `run_drops` (`arena.rs:1855`), after the arena left `Alive`. So `e` describes an initialized value;
for `BufRefs` all `cap` slots are initialized (`buf_alloc` zeroes them; `buf_grow` zeroes the old slots and does not free them). `for_each_lease` relies on the same facts. (b) *The slot is
one the trace visits*: `RefSlot` visits its address, `BufRefs` visits `ptr + i` for all `i < cap`. (c) `counted_edge(s)` is the trace's own classification, so the trace of `u` reports `(s, v)`. By TE
it is a counted lease of `u`. ∎ The order in which `s` was written, moved, reused or overwritten does not occur in the proof.

**Lemma H' (propagation).** If moreover `u` is rooted (Lemma W) or `u ∈ P`, `v` is live and may join `P`.
*Proof.* Lemma B's inductive step, with the edge from Lemma H. Counts, registry and slot are read under one borrow; nothing in between changes them. ∎ `strong_count(u) > 0`, `Alive` or the hint
itself are never used as a proof. A cycle of hints proves nothing, because the end must be in `P` for another reason.

The points required by the plan:

- *Creation, replacement, invalidation, parallel edges, move/drop, E1/E2, growth, enum glue, destruction*: any effect on the hint is allowed by Lemma H; §6 says whether it hits or misses.
- *Loss of a root.* No proof is kept. After pruning, CI holds (Lemma P), and a later loss publishes a candidate as today, so the arena is judged at the same safepoint.
- *CI, Theorem R, Lemma P, Lemma B*: `P` only grows by live arenas, so §9.7 consequences 1-4 hold unchanged. If nothing is rooted and no hint holds, `P = ∅` and nothing is pruned.
- *Certificates (§9.6)*: settled generations take none, as in #511; a partly pruned batch may certify as before.
- *Mandatory `Full`*: pruning is still skipped when it is due. rc-hybrid's `spent` counts only analyses that ran, so fewer sampled `Full`s follow; they are a budget heuristic, not needed for CI.
- *Cost*: at most `1 + 32` units per generation, from the budget of §9.7.
- *Direction of an error*: a missed hint costs an analysis. A wrong one would leak, never free a live arena.

**A new obligation for later work:** if #362 frees outgrown `Ref` buffers it must also disarm their entry. The trace needs that already, so it is no extra condition.

## 8. Evidence, and what it does not show

- `incorrectly_accepted_stale_witnesses = 0` (`bad`) and `incorrectly_proven_live_candidates = 0` (`wrong_proof`; also `bad_owner = 0`) in every cell checked against the exact graph: all variants at
  N=1000 and N=100. The exact graph never feeds a decision.
- 684 cells at N=100 under `debug-runtime`, where the `Full` oracle checks each pruned candidate: no abort. For `a1k` itself: 76 cells and 2,657 accepted hints there, 76 cells and 28,753 at N=1000.
- `unit-tests.txt`: 9 danger cases (root lost, edge dropped/moved/overwritten, parallel edges, growth then drop at the new address, index reused by another target, cycle of hints, owner destroyed and block reused,
  chain broken at the root or middle, transfer between owners) and a random container test, for all variants. The random test
  is thin for `a1k`: it accepted only 34 hints (284 for `d+`), so an implementation needs a generator that stores and polls more often.
- Mutations: accepting a covered slot without looking at its content, and slot invalidation without the growth hook, are both caught by the oracle (`MUT-*`).
- Existing runtime tests with hints on: no oracle abort. The arena suite without the ledger: off 312/312, `a1k` 302/312. With the ledger the suites were run one by one, except two deep-chain tests that are too slow there
  and pass without it. The 10 failures are expectations about what is not pruned or how many units are spent:

  | test | expected | with `a1k` |
  |---|---|---|
  | a_path_through_an_arena_outside_the_batch_proves_nothing | analysis | pruned: the hint names the rooted owner outside the batch, which is the purpose |
  | a_buffer_is_read_only_if_the_budget_covers_all_of_it | 97 slots are too many, analysis | pruned without reading the buffer |
  | an_enum_is_never_traced | 1 unit | still an analysis, 3 units: the enum entry is looked at, not traced |
  | without_a_root_in_the_batch_nothing_is_scanned | 0 units | still an analysis, 2 units: a failed probe |
  | certificates_go_first_... , certificates_come_only_... , an_empty_batch_may_certify_... | an analysis that then certifies | the setup generation is pruned |
  | a_full_that_is_due_is_not_replaced | rc-hybrid setup: an analysis that spends budget | the setup is pruned. The soft-cap `Full` before it passes; the hybrid `Full` was not reached |
  | hybrid_accounts_only_for_analyses_that_ran, pruning_has_its_own_clock | an analysis to account for or to time | pruned |

  The guard that skips pruning when a `Full` is due is unchanged, but its rc-hybrid test must be rebuilt with a shape hints cannot settle.
- The cells really prune, so equivalence is of runs, not of a shadow computation. It is still a prototype: no A/B, no throughput, no RSS.

NOT_RUN: timing and A/B; `SegVec` and `Vec` of enums as programs; `Vec` mutated through a `Ref<Holder>` (the language rejects it; nesting was reached by reading and relinking); the smoke, accept and calibration campaigns
(#503); N=3000 against the exact graph.

One run was interrupted: the machine ran out of memory while three batches of this experiment ran in parallel. The two batches that had not finished (scaling, `a1k` on all programs) were run again in full.

## 9. If the owner decides CONTINUE

A separate plan, not started: a 24-byte hint beside `last_edge`; one more step in `Membership::prove`; Lemma H in RFC §9.7; telemetry for hits and misses; tests of `unit-tests.txt` plus the updated expectations; A/B with the
3% threshold, `op_ref_update`/rc and `adaptive_churn`/rc first, because they pay for the store and the probe and gain nothing.

Risks: the cost of the extra write in `store` is not measured; the older-owner rule is a heuristic that other programs may defeat (cost: today's analysis); `relink_old` stays quadratic.

Decision requested: **CONTINUE** (`a1k`), or `a0` if the store path must not change at all, accepting that it depends on statement order.

## 10. Setup and files

Base 8cb71ea (CI green, checked after the runs). AMD Ryzen AI 9 HX 470, 24 CPUs, shared desktop, rustc 1.97.1. Compiler sha256 26934889..., the one of 501-m9d (`src/` unchanged since). small allocator.

- `experiment.patch` against `crates/bork_runtime`; switches are listed at the top of `witness.rs`. `build.sh`, `run.sh`, `matrix.sh`, `ut.sh`, `sum.py`, `all.v`: the harness, run with `S` set to a work directory.
- `programs/*.t`: sources with `@N@`. `n1000`, `n3000-1`, `n3000-256` (all variants), `n1000-a1k`, `n3000-a1k`, `scale`, `oracle100`, `oracle100-a1k`: raw rows. `MANIFEST.txt`: checksums.
- `[a,b,c]` in `ok`, `bad`, `lost`: read, slot, target. `depth`: exact depth 0, 1, 2, 3, 4+ of candidates without a root by the bound. `solved`: generations settled by #511 without a budget, then with perfect hints of length 1, 2, 3, any.
