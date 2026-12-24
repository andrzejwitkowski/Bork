# Adaptive collector triggers & benchmark report (#394 / RFC 0008 §12.1, §13)

## Layouts and the measured runtime (#517, schema 10)

- **Without `--runtime-lib` the harness measures the archive of `build.rs` that `bork build` links**, the one users get. `--runtime-lib` still names another one, for comparisons with older runtimes; both sides of a comparison must be built the same way.
- `--layout align|pgo|align,pgo` (`bench_adaptive.sh`, and `ab`, `phases` and `paired-diff-retry` of the helper; `ab` also has `--baseline-layout`) builds with `--layout-strict`, always. `pgo` excludes `--runtime-lib`, because it chooses the runtime itself.
- Every row has `layout`: what was requested, what that stands for (`resolved`), what was applied (`effective`), strict, skipped with the reason, state and hash of the profile, hash and origin of the runtime, its codegen units and rustc with LLVM, target and CPU, LLVM of the compiler, linker, and the hash of the program. It is part of `cell_id`.
- **`default` is an alias, and only the compiler knows what it stands for.** The harness stores the alias and the answer. `--layout default` and `--layout none` are different requests, even while they build the same program. When `default` changes (M7), the harness needs no change, and a fallback of the new default is refused like any other.
- The record comes from `bork build --layout-report`, which names the archive the link step used. For `pgo` that is not taken on trust: a second build that names the archive itself must give the same program to the byte. A program that is not what was asked for is deleted and nothing is measured.
- A resumed campaign uses a program of before only if its record is there, describes that file, and names the layout and the runtime of now. Otherwise it stops; it does not rebuild.
- `validate-accept --layout L` checks every row and both programs of every paired difference: the layout, the format of the hashes, that the record is of the measured program and of the runtime of the campaign, and that all rows share one profile, runtime, toolchain, target and linker. New rows need `--layout`; `bench_adaptive.sh` passes `default` if nothing else was asked for.
- **Older rows** (schema 1-9) have no `layout`. That means unknown, not `none`. Without `--layout` a file of only such rows validates as before; with any `--layout` it fails. Old and new rows never form one campaign: `validate-accept` refuses the mix, and `--resume` refuses to append to a file of an earlier schema.
- A compiler that cannot report still runs with `--runtime-lib` and without `--layout`. `accept` refuses such new rows, `smoke`, `calib`, `ab` and `phases` do not.
- The final campaign (#503) needs a profile made for the final runtime (`crates/bork_runtime/pgo/README.md`). A stale one stops the runner before the first cell.

## #526: one classification instead of a rehome and a store

    M0: CONTINUE for M1a, REJECT for M1b (statements that are not adjacent)
    M1a: KEEP PROPOSED. 0.949 (0.941-0.957) of the time with two real compilers and one archive of the runtime
    FORMAL ACCEPTANCE: NOT_RUN (deferred to #503)

An `ArenaRef` local assigned to a `Ref` field was converted twice, once by a rehome and once by the store. The compiler now leaves the rehome out where the proof holds: adaptive class, a local as the source, adjacent statements. The runtime did not change. Reports, proof and counterexamples: `docs/mir/data/526/`.

- The gain is where a program mostly assigns: `op_ref_update` 0.822 and `op_ref_pregate` 0.775 of the time, `adaptive_churn` 0.967, the others level. Three cells are UNRESOLVED on copies and PASS on placements.
- Such an assignment counts one decrement less towards WORK if the slot takes a counted lease and the backward gate is open, and otherwise none less (`None`, the owner itself as the target, before the gate). So **K and WORK are to be calibrated after this change**. With WORK = 0 the collections are the same, and K has no effect there.

## #518: lookups and hashing of `ArenaId` (closed: 40.2% less time)

    M1a (#522): KEEP. A new handle looks each arena up once
    M1b (#523): KEEP. Membership in D is read from the control
    M1c (#524): KEEP. Room for D at the gate, one hash for a new member of S, bounded growth of S
    M1 AS A WHOLE: KEEP. 0.786 (0.780-0.791) of the time of bb07167; rc-hybrid alone 0.794 (0.787-0.800)
    M2 (#527): KEEP. The maps keyed by `ArenaId` hash with splitmix64, each map made anew with another seed: 0.762 (0.756-0.769) of the finished M1
    ALL OF #518: 0.598 (0.592-0.603) of the time of bb07167, 40.2% less, over ten families of programs with layout `none`
    FORMAL ACCEPTANCE: NOT_RUN (deferred to #503)

Reports: `docs/mir/data/518/m0/`, `m1a/`, `m1b/`, `m1c/`, `m1/` for the sum, and `m2/`. Every step was a limited comparison with its own parent on the archive of `build.rs`; `m1/` compares the finished M1 with bb07167 and M1c with M1a + M1b.

**The targeted qualification of M1**

- Every cell of M1 against bb07167 PASSes, on copies and on placements. The `Full`s are the only one that gains nothing (1.004 over placements). In M1c they keep both verdicts, UNRESOLVED over copies and PASS over placements; here they PASS on both.
- M1c against M1a + M1b: no FAIL, all 15 placed cells PASS. `adaptive_fanout` rc, UNRESOLVED in M1c (1.021, 0.991-1.054, copies only), is decided: 0.999 (0.995-1.003) over 42 placements. Six cells stay UNRESOLVED on copies, accepted as such by the owner, and are listed in the report; one of them has a PASS on its placements.
- `rc-hybrid` was timed in all ten families. In six it does exactly the work of `rc`; the four where it does not PASS as well.

**M2**

- Every measured cell PASSes against M1 and against bb07167, but for `arena_baseline`, UNRESOLVED as before. The same source without the new hash is level with M1, so the gain is the hash.
- One gate **FAILed** and stays so: D, the candidates and S alone, with the controls left on SipHash, 1.163-1.358 in three programs. In such a mixed archive SipHash has a second caller and LLVM stops inlining it (`m2/inline.md`). The owner made an exception for that experimental archive only. M2 is one step: all maps keyed by `ArenaId` change together.
- In small programs M2 depends more on the placement of the code (`op_ref_update` 3.0% against 1.3%). The slowest placement is still 0.83 of the fastest of M1 or better. For #517.
- Behaviour: the output of all measured programs and the totals of the collector (10,512 counters) are equal with M1 and M2, but for one page of memory in two runs, which varies without M2 too. The sets that are reclaimed are checked against a `Full` in the tests with the oracle, and random programs reclaim the same sets at the same steps whatever the seeds of the maps are.

**After #518**

- A rehome followed by a store classifies the same edge twice: #526, plan in `docs/superpowers/plans/2026-12-24-526-rehome-store.md`.
- A committed profile for the finished runtime is needed before #503 measures `pgo`. Until then **PGO NOT VALIDATED**, and a build with `--layout-strict` refuses the stale one. A limited control with temporary profiles shows that the gain of M1 and M2 is there with PGO as well: 0.416-0.597 of bb07167 in five programs.

**For #503**

- **The pause of a `Full` over a large D.** A million live arenas: one `Full` of 1.2 s, by far the longest pause of the program (requests then take 1 us). It is the cost of visiting all of D, it was there before #518, and neither M1b (1,202 -> 1,206 ms) nor M1c (1,209 -> 1,214 ms) changes it; M2 makes it 0.9 s (1,198 -> 894 ms). A program made of small `Full`s pays 0.4% for M1b and nothing measurable for M1c. 30,000 arenas take 11 ms, 3,000 take 0.65 ms.
  When a `Full` runs, and whether 1.2 s is acceptable, is a question of policy and calibration (`docs/mir/data/518/m1b/million.py`).
- `arena_baseline`: **UNRESOLVED** in every step (1.00, with an interval of 5% on either side). Its own loops move by up to 18% with their placement.

## #502: truncated closure (implemented, one gate unresolved) and local certificates (study)

    M0: PARTIAL CONTINUE. A: proven (RFC 0008 §9.7, Theorem F) and implemented; `op_ref_update` rc and rc-hybrid UNRESOLVED at the 3% gate, KEEP WITH EXPLICIT EXCEPTION proposed (#517, #503). B0: REJECT. B1: REWORK, separate research issue
    FORMAL ACCEPTANCE: NOT_RUN (deferred to #503)
    UPDATE (#517): on the archive of `build.rs`, the one users get, `op_ref_update` passes: rc 1.000 (0.993-1.007), rc-hybrid 0.996 (0.988-1.003). The exception is closed for that archive only (`docs/mir/data/517/decision.md`)

Requests against a long-lived cache of 3000 nodes. Reports, rows, patches and programs: `docs/mir/data/502/m0/`, `m1/` and, for the production code, `m2/`. *Work* counts what the collector looked at; the times there come from a shared desktop and are indicative. Neither is accepted production performance.

- **A, stop the closure at an arena with a root of its own:** 109-934 times less work when a request leaves a dead cycle pointing at a cache in a lexical `Vec`; at most 1.9 times for a cache in a dynamic holder. The 5% it cost elsewhere came from a second lookup per arena; without it the same programs need 8% fewer cycles than the base.
  Production code: 0.11 of the time of the base for the lexical cache, 0.51 for the dynamic one, 0.90 for the dynamic `Vec` of #512; at N=100,000 a request takes 0.004 ms instead of 25.
- **B0, a certificate over a prefix of ids:** a request in flight gets into it and voids it when it ends.
- **B1, a certificate per group:** 31-416 times less work for a dynamic cache, but it fails when a request takes the reference with `move`, at a write every 100 requests under 256/64, and with many small caches.
- **K/WORK matters more than any of them.** The defaults are 1/0. At 4096/16384 the unchanged runtime does 23-80 units of work per request (20,000 requests) in the programs that cost 21,000-42,000 at 1/0 and 3,000-4,700 at 256/64 (1000 requests), and no variant gains anything. The price is later reclamation and more memory held meanwhile, which was not measured: a question for #503, not a recommendation.

## #512: owner hint for dynamic containers

    RECOMMENDATION: KEEP, if CI is green on the pull request
    FORMAL ACCEPTANCE: NOT_RUN (full smoke, calibration and accept are left to #503)
    #394: OPEN

Contract and proof: RFC 0008 §9.7 (Lemmas H and H'). Rows, hashes, commands and the study behind the choice: `docs/mir/data/512/`. Base 8cb71ea (#511), candidate 9c94444, same compiler. Shared desktop, not
isolated, one process at a time.

**What it does.** The domain remembers one place where an edge was last stored (owner, slot, target; 24 bytes). At a safepoint it proves the target live only if the owner has a root of its own, a registry entry of the owner
covers the slot, and the slot holds the target now. Nothing keeps the hint current: a stale one misses. **It serves the construction of graphs in dynamic containers, not arbitrary later changes.**

### Building a graph held by a `Vec` in a dynamic arena

Time of the build phase, one run of the base and the median of 3 of the candidate. `p.back = cur` before the push. With the link after the push the numbers
are the same at 1/0, but **at 256/64 the base was linear already** (N=10,000: 3 analyses, 21.7 ms against 20.4), so the hint gains nothing there. All cells: `scale.md`.

| N | policy, K/WORK | base ms | candidate ms | analyses | members + edges |
|---|---|---|---|---|---|
| 1000 | rc, 1/0 | 34.9 | 4.2 | 999 -> 1 | 1,502,493 -> 2,998 |
| 3000 | rc, 1/0 | 326 | 7.5 | 2999 -> 1 | 13,507,493 -> 8,998 |
| 10,000 | rc, 1/0 | 4098 | 23.2 | 9999 -> 1 | 150,024,993 -> 29,998 |
| 100,000 | rc, 1/0 | TIMEOUT (20 s) | 268 | 1 | 299,998 |
| 3000 | rc-hybrid, 1/0 | 441 | 7.2 | 4498 -> 1 | 22,513,485 -> 8,998 |
| 10,000 | rc-hybrid, 1/0 | 5675 | 23.0 | 14,998 -> 1 | 250,044,985 -> 29,998 |
| 100,000 | rc-hybrid, 1/0 | TIMEOUT (20 s) | 279 | 1 | 299,998 |
| 10,000 | rc, 256/64 | 393 | 20.5 | 903 -> 1 | 13,639,905 -> 29,998 |
| 100,000 | rc, 256/64 | TIMEOUT (20 s) | 239 | 1 | 299,998 |

The work is linear in N, and the check costs 3 units per element (299,997 at N=100,000). Work is not time: at N=3000 it falls 1501x and the build time 43x. Peak RSS is that of the graph (64 MB at N=100,000; at 10,000 9.6 against 10.6 MB).
The final reclamation does not change (3.4 against 3.9 ms at N=10,000).

### Changing links between old elements (100 changes, rc, 1/0)

| N | base ms | candidate ms | analyses |
|---|---|---|---|
| 3000 | 46.2 | 46.4 | 200 -> 200 |
| 10,000 | 182 | 182 | 200 -> 200 |
| 100,000 | not reached | 5255 | 200 |

So at N=100,000 the whole program takes 5.6 s, of which the build is 0.27 s and these 100 changes are 5.3 s.

**Not improved.** Such a candidate's last store is long past, so the hint names something else, and every change analyses the graph.

### Throughput A/B (21 pairs, candidate / #511, small, gate 1.03)

| workload | off | rc | rc-hybrid |
|---|---|---|---|
| `op_ref_update` | 1.003 | 1.008 | 1.014 |
| `op_ref_pop` (gate closed) | 1.014 | 1.010 | 1.009 |
| `adaptive_churn_noalloc` | 0.995 | 0.993 | 1.004 |
| `adaptive_churn` (every check fails) | - | 1.021; again 0.994, 1.008 | 0.996 |
| `arena_baseline` (gate closed) | - | 1.003 | - |
| `adaptive_fanout`, N=10,000 | - | 0.920 | 0.952 |
| `repeat_decrement_phased` (`Vec` in a lexical arena), N=10,000 | - | 1.003 | 1.001 |

The candidate against itself gives 1.025 (`op_ref_update`) and 0.995 (`adaptive_churn`), so differences of 2% are within the noise of this host. Instructions: `op_ref_update` +0.3%, `adaptive_churn` +0.6% (rc) and
+0.4% (rc-hybrid), `op_ref_pop` 0.0%.

- *The first implementation failed*: `adaptive_churn`/rc 1.035, 1.037, 1.076, 1.020 with +3.1% instructions. It looked arenas up four times per check. Three lookups were redundant and are gone; no parameter was changed.
- *A failed check.* `adaptive_churn` has the cheapest one (the owner has no root). The dearest, 33 units, takes about 30 ns more than no check (`hint-costs.txt`); no workload has it.
- *Cumulative.* Against #509: `op_ref_update` 1.031 (rc; again 1.003, 1.015) and 0.997, `adaptive_churn` 0.998 and 0.995, `adaptive_churn_noalloc` 1.009 and 1.002, `op_ref_pop` 1.018 and 1.078. The last is noise: three more series give 1.005, 1.002 and 1.010, and the
  instruction counts are equal to 0.01%. Against the runtime before #509: `adaptive_churn` 1.022 and 1.008, `op_ref_update` 0.77, `adaptive_churn_noalloc` 0.72 and 0.67, `op_ref_pop` 1.00.

### Correctness

Every pruned candidate is checked against a `Full` analysis in tests and under `debug-runtime`. Random container sequences reclaim the same arenas at the same steps with and without the hint (3235 hits, every kind of miss). 19 mutations, all
detected. `ArenaControl` stays at 64 bytes; no hook on release, move, drop, growth, creation or destruction.

## #511: propagation inside the batch

    RECOMMENDATION: KEEP
    FORMAL ACCEPTANCE: NOT_RUN (full smoke, calibration and accept are left to #503)
    #394: OPEN

Contract and proof: RFC 0008 §9.7 (Lemma B). Specification: `docs/superpowers/plans/2026-12-23-511-batch-propagation.md`. Rows, hashes and commands:
`docs/mir/data/511/`. Base 8d58c39 (M9d), candidate 66d06a7, same compiler. Shared desktop, not isolated. All numbers are of the production code; those
of the prototype are in the #507 section below.

**What it does.** A candidate with a root proves the candidates it points to, and so on, inside one batch. The scan may spend `64 + 32 * N0` units (registry
entries and slots), where `N0` counts the candidates without a root of their own.

### `adaptive_fanout`

| N | policy, K/WORK | base ms | candidate ms | analyses | members + edges |
|---|---|---|---|---|---|
| 1000 | rc, 1/0 | 51 | 3.9 | 1000 -> 1 | 1,501,501 -> 3,001 |
| 3000 | rc, 1/0 | 346 | 8.4 | 3000 -> 1 | 13,504,501 -> 9,001 |
| 10,000 | rc, 1/0 | 4108 | 16.6 | 10,000 -> 1 | 150,015,001 -> 30,001 |
| 10,000 | rc, 256/64 | 419 | 15.0 | 1001 -> 1 | 15,042,001 -> 30,001 |
| 100,000 | rc, 1/0 | TIMEOUT (20 s) | 316 | 1 | 300,001 |
| 100,000 | rc, 256/64 | TIMEOUT (20 s) | 307 | 1 | 300,001 |

rc-hybrid gives the same counts and similar times (`scaling.jsonl`). The work is linear in N. From 10,000 to 100,000 nodes the time grows 19x, most of it outside the collector
(pruning takes 31 ms of 316). The one analysis is the one that finds the dead cycle at the end. **The matrix cells that timed out in M9d are ok** in both
allocators, both policies and at both 1/0 and 256/64: 8 of 8, 0.21-0.46 s. The base at N=100,000 and 1/0 was not run again; its TIMEOUT is that of M9d.

### Width of the nodes (N=3000, rc)

| handle slots per node | K/WORK | analyses | proven by propagation | units | candidate ms (base) |
|---|---|---|---|---|---|
| 2 | 1/0 and 256/64 | 1 | 2999 of 3001 | 11,996 and 6,598 | 8.4 and 5.4 (346 and 37) |
| 22 | 1/0 and 256/64 | 1 | 2999 and 2997 of 3001 | 71,976 and 66,600 | 16.7 and 17.1 (1482 and 178) |
| 64 | 1/0 | 1 | 2999 of 3001 | 197,934 | 28.6 (3578) |
| 64 | 256/64 | 334 (fallback) | 1665 of 3001 | 117,216 | 385 (372) |

64 slots at 256/64 are past the budget of 32 per candidate: about half of a batch is proven, the rest is analysed as before. The constants stay as they are.

### Cost of a scan

`prune` alone, p50 of 1000 calls, two runs:

| batch | units | direct roots only | with propagation |
|---|---|---|---|
| 1 wide root, 1 held outside: nothing proven | 96 | 0.12-0.27 us | 0.42-0.43 us |
| 1022 wide roots, 2 held outside: nothing proven | 128 | 34-63 us | 34 us |
| 512 wide roots, 512 held outside: nothing proven | 16,448 | 25-39 us | 62 us |
| 1 root with 33,000 slots, 1023 held outside: nothing proven | 32,800 (the maximum) | 16-25 us | 79 us (p99 125-176, max 490) |
| a chain of 1024, all proven | 2,046 | 25-35 us | 47-74 us |

*The 2x warning threshold is passed* by failed scans, up to 5x at the maximum budget. Explained: a unit costs about 2 ns, and direct pruning alone is very cheap. A
failed scan is always followed by an analysis of at least `N0` arenas. In whole programs where the scans fail it does not show: 64-slot nodes at 256/64
0.993 (0.974-1.010), dynamic `Vec` at 1/0 0.998 (0.994-1.004), 21 pairs each.

### Throughput A/B (21 pairs, candidate / M9d, small, gate 1.03)

| workload | policy | median | interval | verdict |
|---|---|---|---|---|
| A/A `op_ref_update` | off | 0.996 | 0.990-1.005 | (noise) |
| `op_ref_update` | off | 1.008 | 1.004-1.018 | PASS |
| `op_ref_pop` (pre-gate) | off / rc / rc-hybrid | 1.014 / 0.995 / 0.990 | up to 1.021 | PASS x 3 |
| `arena_baseline` (pre-gate) | rc | 0.840 | 0.833-0.846 | PASS (code placement, as in M9d; no gain is claimed) |
| `adaptive_churn` | rc | 0.995 | 0.982-1.006 | PASS |
| `adaptive_churn_noalloc` | rc | 1.013 | 1.011-1.022 | PASS |
| `op_ref_update` | rc | **1.089**, then 1.015 / 1.010 / 1.002 | 1.076-1.104, then up to 1.025 | first series REGRESSION, **not confirmed** |

`op_ref_update` / rc: every candidate has a root, so no scan ever runs. The candidate executes 0.15% more instructions; cycles are 1.009, 1.006 and 0.989 of the base in
three rounds. The cause of the first series was not found.

### Correctness

- Runtime suite in debug, `debug-runtime` and release: 348 / 412 / 348 passed, 0 failed. Compiled suites (7) and lease audits: 0 failed. The rest is left to CI.
- The oracle now checks every pruned candidate against a `Full` analysis. 600 random programs, each run with the ordinary poll, the certificate, direct roots and
  propagation: the same arenas reclaimed at the same safepoint, the same generation left behind.
- 13 mutations, all caught (`mutations.txt`).

### Limits

- Only through candidates of the batch, and never through an enum. The dynamic `Vec` at 1/0 stays quadratic (#512); at 256/64 it runs half the analyses (547 -> 268, rc).
- The budget bounds steps, not time.

## #507: a certificate that survives additive changes

    DECISION: REJECTED after a census, nothing implemented
    #394: OPEN

#507 wanted the certificate of #500 to survive changes that only add edges, to make building a large graph cheap. #509 made the case it was
opened for linear (`repeat_decrement_phased`, N=3000: 642 -> 6.6 ms). This census asks what is left for #507. Runtime 8d58c39 plus a throwaway patch;
data, hashes and field names: `docs/mir/data/507/`. Counts, not timings, unless marked. Shared desktop.

**What is left.** In the 32 workloads of the matrix (rc, K=1/WORK=0, reduced sizes) only `adaptive_fanout` still runs more than one analysis that finds
no garbage. A graph held by a `Vec` in a dynamic arena, which the matrix does not have, is the second shape. Both are quadratic: 4.3-5.0 s at N=10,000.

**What #507 would save.** The weakest sound certificate: since the last state without garbage no edge between arenas is lost, no arena has lost its last
root, and every new arena has one. N=3000:

| shape | policy, K/WORK | analyses without garbage | settled by #507 | work saved |
|---|---|---|---|---|
| `adaptive_fanout` | rc and rc-hybrid, 1/0 | 2999 | 0 | 0 |
| `adaptive_fanout` | rc and rc-hybrid, 256/64 | 300 | 0 | 0 |
| dynamic `Vec` | rc, 1/0 | 3000 | 0 | 0 |
| dynamic `Vec` | rc-hybrid, 1/0 | 4499 | 1499 | 40% (1.7x) |
| dynamic `Vec` | rc, 256/64 | 546 | 0 | 0 |
| dynamic `Vec` | rc-hybrid, 256/64 | 547 | 1 | 0.4% |

The gate was 10x in either shape. The 1.7x are `Full` analyses that R-hybrid's budget makes due between two insertions; the build stays quadratic.

- **Why.** Building moves roots instead of only adding edges (RFC 0008 §9.6). In `fanout` every step takes the last root of the previous node.
- **The share of additive changes is misleading.** All epoch hooks of the `fanout` build are additive (3000 of 3000 intervals), yet no certificate survives:
  the root goes with a lexical release, which is no graph change.
- **An unmoved base is not a way out.** It would settle all 2999 of `fanout` at 1/0 and it is unsound: `unshifted_base.bork` makes it hide a dead pair.
  The sound variant hid none in any run.

**What would help.** Following edges inside the batch: a candidate with a root proves the candidates it points to, and so on (Lemma P, §9.7, allows
dropping them). A prototype limited to 16 slots per candidate:

| shape, N=3000 | policy, K/WORK | analyses | work |
|---|---|---|---|
| `adaptive_fanout` | rc and rc-hybrid, 1/0 | 3000 -> 1 | 13.5 M -> 9,001 |
| `adaptive_fanout` | rc and rc-hybrid, 256/64 | 301 -> 1 | 1.36 M -> 9,001 |
| dynamic `Vec` | rc and rc-hybrid, 1/0 | unchanged | unchanged |
| dynamic `Vec` | rc / rc-hybrid, 256/64 | 547 -> 269 / 548 -> 404 | 2.0x / 1.3x less |

- `fanout` as a whole process: N=10,000 in about 40 ms instead of 4.4-5.0 s, N=100,000 in 0.2-0.45 s (`times.txt`, three runs with the prototype, one without).
- It needs no new field and nothing on store, retain or release. It reads no slot unless a batch has a candidate without a root.
- 112 runs against the `Full` oracle, half of them with the prototype: no difference. Output and destroyed arenas are equal with and without it.
- It is a prototype: no A/B against the 3% gate, no full matrix, no test in the repository. That is left to #511 (done, above).

**Still open.** The dynamic `Vec` stays quadratic at the defaults: its buffer has N edges, so a bounded scan cannot use it.
It needs a stored witness, and `ArenaControl` has no free bytes.

## M9d (#501): candidates with a proven external root

    RECOMMENDATION: KEEP, with two cells measured as REGRESSION: arena_baseline (code placement) and adaptive_churn / rc (real, about 2.4%)
    FORMAL ACCEPTANCE: NOT_RUN (full smoke, calibration and accept are left to #503 by the owner's decision)
    #394: OPEN

Contract and proof: RFC 0008 §9.7. Specification: `docs/superpowers/plans/2026-12-23-501-m9d-root-witness.md`. Census before the
implementation: `docs/mir/data/501-m9d/m0.md`; raw rows, hashes and the script are beside it. Base db89c2b (M9c), same compiler on
both sides. Shared desktop, not isolated. "Final" below is the runtime of
274b1be; the other tables are of 57e38b9 and were not repeated.

**What it does.** Each arena keeps an upper bound on the leases it has from other dynamic arenas. A candidate with more leases than
that has a root outside, so R drops it without building a graph.

### Final targeted A/B (274b1be, small, rc, 21 pairs)

| workload | against | median | interval | verdict |
|---|---|---|---|---|
| `arena_baseline` (pre-gate) | M9c | 1.187 | 1.157-1.194 | **REGRESSION** (placement, below) |
| `adaptive_churn` | M9c | 1.040 | 1.035-1.046 | **REGRESSION** (real cost about 2.4%, below) |
| `adaptive_churn` | 57e38b9 | 1.019 | 1.012-1.025 | PASS |
| `op_ref_update` | M9c | 0.762 | 0.757-0.765 | PASS |
| `op_ref_update` | 57e38b9 | 0.952 | 0.950-0.956 | PASS |

`repeat_decrement_phased` N=3000, REP=5000, K=1/WORK=0, median of 5: build 641.5 ms (M9c), 6.8 ms (57e38b9), **6.6 ms** (final); loop 2.59 / 2.57 /
2.59 ms. Pruning itself took 0.63 ms for 25,000 generations, 25 ns each and at most 100 ns, clock readings included.

**`arena_baseline` is code placement.** `main` takes 99.6% of the cycles, and its instructions are identical in both binaries once addresses are masked. An
unused block of 0 to 176 bytes was linked in front of the same objects, for both runtimes:

| address of `main` mod 64 | base, M cycles | final, M cycles | front-end stalls, M |
|---|---|---|---|
| 0 | 113.5-114.1 | 113.6-115.5 | 36-40 |
| 16 | 97.5-98.9 | 97.3-98.9 | 24-25 |
| 32 | 99.6-100.8 | 101.0-101.9 | 26-27 |
| 48 | 106.7-108.8 | 106.3-109.2 | 26-28 |

The median over the 12 placements is 103.7 (base) and 104.1 (final). The A/B compares offset 16 (base, 0x18450) with offset 0 (candidate, 0x183c0).
No padding or alignment was added to the product, and the measured verdict stays.

**`adaptive_churn` / rc is a small real cost.** Over 12 placements the final runtime needs 1.024x the cycles of M9c (0.8% more instructions, 1.005-1.043 by
placement; 57e38b9: 1.021x). Every batch there is a dead pair: the check of its two candidates never pays off. The 3% gate of M9 is for Off and
pre-gate cells, so this cell does not break it.

### Building a live graph (`repeat_decrement_phased`, K=1, WORK=0, small; median of 3, one run from N=10000)

| policy | N | build ms, M9c -> M9d | build members+edges | loop ms |
|---|---|---|---|---|
| rc | 1000 | 67.4 -> 2.6 | 3,004,997 -> 0 | 2.41 -> 2.44 |
| rc | 3000 | 642.0 -> 6.6 | 27,014,997 -> 0 | 2.73 -> 2.57 |
| rc-hybrid | 3000 | 510.8 -> 6.8 | 27,017,996 -> 0 | 2.66 -> 2.63 |
| rc | 10,000 / 30,000 / 100,000 | 21.6 / 65.4 / 222.1 (M9d) | 0 | 2.5 / 2.7 / 3.0 |
| rc-hybrid | 10,000 / 30,000 / 100,000 | 21.3 / 65.1 / 248.2 (M9d) | 0 | 2.5 / 2.7 / 3.0 |

The build is linear in N. `tracing` at N=100,000 is still a TIMEOUT (60 s). With the certificate switched off the candidate gives the
same times: in this workload pruning alone is enough. The loop used to be settled by certificates and is now settled by pruning.

### Matrix cells that timed out in M9c (N=100,000, 20 s, one run each)

`adaptive_chain`, `adaptive_scc`, `adaptive_mixed_100`, `repeat_decrement_big_live_graph` and `small_dead_cycle_in_big_graph`, both R
policies and both allocators: **all 20 cells are ok, in 0.2-0.8 s**, at the defaults and at K=256/WORK=64. `adaptive_fanout` is still
a TIMEOUT in all 4: the previous node is held only by the new one, which a direct root does not show. The other cells of the
matrix were NOT_RUN.

### Throughput A/B (21 pairs, candidate / M9c, gate 1.03)

| workload | alloc | policy | median | interval | verdict |
|---|---|---|---|---|---|
| A/A `op_ref_update` | small | off | 0.997 | 0.992-1.004 | (noise) |
| `adaptive_churn_noalloc` | small | off | 0.980 | 0.972-0.991 | PASS |
| `adaptive_churn_noalloc` | paged | off | 0.982 | 0.970-0.999 | PASS |
| `op_ref_update` | small | off | 0.955 | 0.950-0.962 | PASS |
| `op_ref_pop` (pre-gate) | small | off / rc / rc-hybrid | 0.976 / 0.984 / 0.990 | up to 1.004 | PASS x 3 |
| `arena_baseline` (pre-gate) | small | rc | 1.185 | 1.151-1.197 | **REGRESSION**, see below |
| `op_ref_update` | small | rc / rc-hybrid | 0.787 / 0.799 | up to 0.802 | PASS x 2 |
| `adaptive_churn_noalloc` | small | rc / rc-hybrid | 0.803 / 0.673 | up to 0.809 | PASS x 2 |
| `adaptive_churn` | small | rc | 1.020 | 1.014-1.038 | **UNRESOLVED** |
| `adaptive_churn` | small | rc-hybrid | 1.020 | 1.014-1.028 | PASS |
| `ref_baseline` | small | rc / rc-hybrid | 1.010 / 1.012 | up to 1.023 | PASS x 2 |
| `adaptive_churn` | small | tracing | 0.997 | 0.994-1.004 | PASS |

Against M8, `adaptive_churn_noalloc` small: off 0.992 (0.975-0.999), rc 0.637, rc-hybrid 0.546.

- **`arena_baseline`.** Code placement, shown above. It probably also explains the reverse result of M9b (0.842) in this cell.
- **`adaptive_churn`.** Every batch is a dead pair, so nothing is ever pruned: this is the pure cost of the bound and the check. Resolved above.
- **Instructions**, candidate / base: `op_ref_update` 0.947 (off) and 0.833 (rc), `op_ref_pop` 0.98, `ref_baseline` 1.012. The first version
  cost 2-4%; inlining the steps of a store and one lookup less per adaptive store more than paid for it.

### Correctness

- Runtime tests: debug, `debug-runtime` and release, 0 failed. They include the `Full` oracle on every R collection, the bound against the ledger, and
  random programs whose state after every poll equals that of the ordinary poll. Targeted compiled suites and the corpus lease
  audit: 0 failed. The remaining workspace tests were left to CI.
- Nine mutations of the bound, its store/register key, the requalification and the due `Full` are all caught (`mutations.txt`, final code).
- Churn on a long-lived arena, 111,000 rounds: the bound stays exact and no arena becomes unknown.

### Limits

- The bound rests on two contracts of the slot protocol that the MIR verifier enforces (RFC §9.7, Lemma K).
- Only direct roots. A container that itself lives in a dynamic arena hides them: work fell 3x (rc) and 2x (rc-hybrid) there in the census, still
  quadratic. Together with `adaptive_fanout` that needs a proof along a path, which is a separate issue.
- Handles taken out by address and enum payloads leave the bound too high; such arenas are analysed as before.
- With more than 1024 candidates a `Full` is due first, so at K=4096/WORK=16384 `chain` and `churn_noalloc` do not gain.
- #507 (a certificate that survives additive changes) aimed at the same build cost. It was judged again on `adaptive_fanout` and dynamic
  holders, the only cases measured here that remain slow, and rejected (above).
- The extra dynamic arena M9a could not explain is the emptied source of the `copy_into` in `vecNew`; the `Vec` buffer of these
  workloads is in a lexical arena.

## M9c (#500): R-Memo, the liveness certificate

    TECHNICAL FOUNDATION: READY PENDING CI (Theorem C accepted by the owner)
    PERFORMANCE: UNRESOLVED (op_ref_update / rc and adaptive_churn / tracing)
    MERGE AUTHORIZED WITH PERFORMANCE EXCEPTION
    FORMAL ACCEPTANCE: ACCEPT BLOCKED (#503)
    #394: OPEN

**The exception.** The plan of #500 asks for `PERFORMANCE KEEP` before the merge. That gate is **not** met. The owner
authorized the merge without it, given correct behaviour, green CI, the results below and no new confirmed regression. Both
unresolved cells are to be measured again on an isolated host in #503 and keep their status until then:

| cell | measured | status |
|---|---|---|
| `op_ref_update` small rc | 1.036 / 1.021 / 1.067 in three builds | UNRESOLVED (REGRESSION / PASS / REGRESSION) |
| `adaptive_churn` small tracing | 1.026 (1.018-1.034) | UNRESOLVED |

**What was measured.** All numbers are of the artifacts in `MANIFEST.txt`, built from `f4333da`. Later commits change the
array checks of the compiler, the accept validator and documents, not the runtime; nothing was measured on them, and the
full campaign is not repeated for this PR.

Contract and proof: RFC 0008 §9.6. Raw rows, `cells.md`, `MANIFEST.txt` and the script: `docs/mir/data/500-m9c/`. Baseline
49ee751 (M9b), each side with its own compiler. Shared desktop, not isolated; A/B and phases pinned to CPU 2.

### Stable loop (`repeat_decrement_phased`, K=1, WORK=0, small, median of 3; N=10000 one run)

| policy | N | REP | build ms, M9b -> M9c | loop ms, M9b -> M9c | loop analyses | loop certified no-ops |
|---|---|---|---|---|---|---|
| rc | 3000 | 5000 | 1578.7 -> 639.5 | 2260.9 -> 2.53 | 10,000 -> 0 | 10,000 |
| rc-hybrid | 3000 | 5000 | 1314.8 -> 514.7 | 1928.4 -> 2.58 | 10,000 -> 0 | 10,000 |
| rc | 10000 | 5000 | 8234.7 (M9c) | 2.69 (M9c) | 0 | 10,000 |
| rc-hybrid | 10000 | 5000 | 6411.4 (M9c) | 2.63 (M9c) | 0 | 10,000 |

No analysis in the loop for any N (1000, 3000, 10000), REP (1000, 5000) or allocator; `tracing` is unchanged. The build
gains because a node takes 2 analyses instead of 5, but it is still quadratic: every added arena voids the certificate
(#507). At K=256/WORK=64, **N=100000 is a TIMEOUT (60 s, in the build) under all three policies**; as a diagnostic, N=30000
builds in 8.0 s (rc) and 6.4 s (rc-hybrid) with one analysis in the loop.

`tests/trigger_safepoint.rs` runs the loop on a cycle whose construction opens the gate only with its last edge, at
N = 10000 and 100000 on the production archive: no analysis after the warm-up, and the cycle is collected when its root goes.

### Throughput A/B (21 pairs, candidate / M9b, gate 1.03)

| workload | alloc | policy | median | interval | verdict |
|---|---|---|---|---|---|
| A/A `adaptive_churn_noalloc` | small | rc-hybrid | 0.970 | 0.963-0.975 | (noise) |
| `adaptive_churn_noalloc` | small | off | 1.005 | 0.993-1.020 | PASS |
| `op_ref_pop` (pre-gate) | small | off | 1.005 | 1.000-1.011 | PASS |
| `op_ref_pop` (pre-gate) | small | rc | 1.002 | 0.994-1.004 | PASS |
| `op_ref_pop` (pre-gate) | small | rc-hybrid | 1.020 | 1.016-1.028 | PASS |
| `arena_baseline` (pre-gate) | small | rc | 1.001 | 0.995-1.008 | PASS |
| `op_ref_update` | small | off | 1.009 | 1.004-1.020 | PASS |
| `adaptive_churn_noalloc` | paged | off | 1.004 | 0.998-1.014 | PASS |
| `adaptive_churn_noalloc` | small | rc | 0.784 | 0.778-0.792 | PASS |
| `adaptive_churn_noalloc` | small | rc-hybrid | 0.729 | 0.725-0.733 | PASS |
| `adaptive_churn_noalloc` | paged | rc | 0.732 | 0.721-0.737 | PASS |
| `adaptive_churn_noalloc` | paged | rc-hybrid | 0.723 | 0.719-0.729 | PASS |
| `adaptive_churn` | small | rc | 0.986 | 0.980-0.991 | PASS |
| `adaptive_churn` | small | rc-hybrid | 1.006 | 1.000-1.017 | PASS |
| `ref_baseline` | small | rc | 0.996 | 0.991-1.008 | PASS |
| `ref_baseline` | small | rc-hybrid | 1.013 | 1.004-1.027 | PASS |
| `op_ref_update`, 3 builds | small | rc | 1.036 / 1.021 / 1.067 | 1.032-1.039 / 1.016-1.023 / 1.062-1.069 | REGRESSION / PASS / REGRESSION |
| `op_ref_update`, 3 builds | small | rc-hybrid | 1.018 / 1.009 / 1.019 | 1.012-1.027 / 1.003-1.014 / 1.015-1.021 | PASS x 3 |
| `adaptive_churn` | small | tracing | 1.026 | 1.018-1.034 | UNRESOLVED |

**Off and pre-gate meet the 3% gate in every cell.** `op_ref_update` retargets edges in every iteration, so no certificate
is ever used. It is the worst case, and one of the two reasons this stage is not `KEEP`: `rc` passed in one of three builds. The
compiler is not byte-reproducible, so each build has another layout; the same runtime moves by 5 points between builds and the
A/A cell is itself 3% off, so this host cannot settle a 3% question here. Before the backoff of RFC §9.6 the cell measured
1.046-1.072 in five of six runs, and user-mode instructions were +2.8% against +1.1% now. An isolated host (#503) has to
decide it.

Cumulative against M8: `noalloc small rc-hybrid` **0.794** (0.790-0.804), where M9b had measured 1.077; `rc` 0.852; `off`
1.018 (1.008-1.027, PASS).

### Cost and memory

| item | value |
|---|---|
| check of a certificate | 1-2 ns |
| net-zero retain/release pair under one | 12 ns (nothing else changed), 26 ns (32 or 1023 changed arenas) |
| whole certified no-op, batch 1 / 32 / 256 / 1025 | 50 / 100 / 100 / 100 ns (runtime only) |
| 1023 changes plus the next certificate | 12.9 us |
| `certified_ns` / no-op in the loop, clock reads included | about 30 ns |
| map | at most 1024 entries, 1792 slots (about 30 KB) once more than 8 arenas differ; nothing in Off and tracing |
| `ArenaControl` | unchanged |

Peak RSS, candidate minus M9b in single A/B captures: -224 to +284 KB, both signs.

Pauses of real collections, `phased` N=3000 (ns): rc p50/p95/p99/max 100,817 / 223,283 / 233,793 / 666,053 (M9b 205,100 /
257,416 / 280,720 / 661,164). The distributions are not like for like: the certified no-ops are not in it.

### Compatibility

| compiler | runtime | result |
|---|---|---|
| this PR | this PR | certificates used, `miss_legacy = 0` |
| 49ee751 | this PR | ordinary polls: `certified_noop = 0`, all collections `miss_legacy` |
| this PR | 49ee751 | weak fallback, `not_instrumented` |

Real archives (`mixed.jsonl.gz`) and, in the tests, simulated ones on release and debug. Compilers before 6374bfb lack the
`SlotTake` hook and are covered on the release runtime only.

### Compiler defects found by the coverage audit

Both existed in 49ee751 and gave a counted lease the wrong owner, which `debug-runtime` rejects and a certificate must not
rest on: a store through a `var` that views an object's array (`var a = h.items; a[0] = r`) is now an error
(`borrowed-store-escapes`), also when the view and the store are on different sides of a closure; and a store of a `move` closure into its own captures now belongs to its environment's arena.
**The first one rejects programs that used to compile.**

### Smoke, calibration, accept

- **Smoke**, 256 cells beside M9b (`cells.md`): 212 ok on both sides, 44 inherited TIMEOUT (20 s), **no new failure** and none
  resolved.
- **Calibration** (3 runs, 15 s): ok 22/30 at 1/0, 24/30 at 256/64, 30/30 at 4096/16384. `repeat_decrement_big_live_graph`
  still exceeds the limit in its build in all six cells of the first two. Defaults are unchanged.
- **Accept** (5 runs, K=1, WORK=0, 1800 s, exit code 1): 108 ok, 46 `INCOMPLETE(median_lt_50ms)`, 44 TIMEOUT (30 s), 58 cells and
  all 16 paired-diff checks NOT_RUN. **BLOCKED**; the host is not isolated either. Left to #503.

## M9b (#499): graph epoch telemetry

    ARCHITECTURE: KEEP (recommendation)
    TECHNICAL FOUNDATION: READY PENDING CI
    FORMAL ACCEPTANCE: ACCEPT BLOCKED
    #394: OPEN

Harness changes made after the campaign (the rows and their `harness_sha256` remain those of `bc7fd6a`; nothing was
measured again): `pre_gate` rejects a `not_instrumented` capture instead of crashing; `validate_epoch` requires an epoch
record for every marker that has work lines; past its budget the runner still reuses a completed cell, and `tables.py`
no longer lets a failed or skipped retry of the same configuration hide an `ok` result. The new marker rule finds no
mismatch in the stored data (smoke rows keep only the `exit` work lines, so their markers were compared with the
snapshot markers), and `cells.md` regenerates unchanged.
`validate_epoch` was then tightened again: `comparable = analyses - 1`, changed comparisons need invalidations, no
analysis before the gate, consistent deltas, the markers of the measurement kind and both work kinds, and an Off capture
with an epoch line is no pre-gate proof. The stored rows satisfy the new rules.

The budgets are checked between cells (A/B) and between matrix cells (smoke), so a running series can pass them. A
strict wall-clock limit is required before the formal campaign (#503).

Raw rows, per-cell table and reproduction script: `docs/mir/data/499-m9b/` (`MANIFEST.txt` has commits, hashes,
toolchain and host). Candidate `bc7fd6a`; bases: before M9b `6bb6f84`, PR 1 core `6374bfb`, M8 `8db36a9`. Shared desktop,
not isolated, `powersave` governor; A/B and phases pinned to CPU 2. The session was interrupted once during smoke; it was
resumed with the same binaries (completed cells reused).

### Stable loop (mandatory)

`repeat_decrement_phased`, K=1, WORK=0, N=3000/REP=5000 and N=1000/REP=1000, both allocators, `rc`, `rc-hybrid`,
`tracing`: all 12 ok. In the loop `delta_epoch = 0` and `delta_invalidations = 0`; every analysis there (10,000, or
2,000 at the small scale) was comparable and unchanged, and `stable_ns == observed_ns`. Analyses, members and edges are
identical to the M9a rows at the same K/WORK in all 12.

### Throughput A/B (21 pairs, one series, candidate / baseline, gate 1.03)

Before M9b (compiler and runtime) against the candidate:

| workload | alloc | policy | median | interval | verdict |
|---|---|---|---|---|---|
| A/A `adaptive_churn_noalloc` (candidate twice) | small | rc-hybrid | 0.995 | 0.987-1.006 | PASS |
| `adaptive_churn_noalloc` | small | off | 1.010 | 0.990-1.019 | PASS |
| `adaptive_churn_noalloc` | small | rc-hybrid | 1.037 | 1.027-1.042 | UNRESOLVED |
| `adaptive_churn_noalloc` | paged | off | 1.005 | 0.997-1.014 | PASS |
| `adaptive_churn_noalloc` | paged | rc-hybrid | 1.029 | 1.022-1.034 | UNRESOLVED |
| `adaptive_churn` | small | rc-hybrid | 1.028 | 1.020-1.033 | UNRESOLVED |
| `op_ref_pop` (pre-gate) | small | off | 1.005 | 0.999-1.018 | PASS |
| `op_ref_pop` (pre-gate) | small | rc | 1.006 | 1.003-1.014 | PASS |
| `op_ref_pop` (pre-gate) | paged | off | 1.007 | 1.001-1.014 | PASS |
| `arena_baseline` (pre-gate) | small | rc | 0.842 | 0.837-0.849 | PASS |
| `ref_baseline` | small | rc | 1.012 | 1.008-1.021 | PASS |
| `adaptive_churn_noalloc` | small | tracing | - | - | TIMEOUT (baseline, 30 s) |
| `adaptive_scc` | small | rc-hybrid | - | - | TIMEOUT (baseline, 30 s) |

The `arena_baseline` speed-up has no identified cause (the fixture uses no adaptive reference); it is not claimed as a
gain.

This PR alone (PR 1 runtime against the candidate, same compiler): `noalloc small rc-hybrid` 1.017 (1.008-1.021, PASS),
`noalloc small off` 1.001 (PASS), `op_ref_pop small rc` 0.996 (PASS).

Cumulative against M8 (M8 runtime built with the pre-M9b compiler, candidate with the candidate compiler, so codegen
differences are included): `noalloc small off` 0.993 (PASS), `noalloc small rc-hybrid` **1.077
(1.071-1.083, REGRESSION)**. M9a already measured 1.055 for this cell against M8 in an earlier session, so most of it is
inherited; the two numbers come from different sessions and are not subtracted.

### Telemetry

| workload (`rc-hybrid`, small) | unchanged / comparable | stable / observed |
|---|---|---|
| stable loop of `repeat_decrement_phased` | 100% | 100% |
| `adaptive_churn_noalloc` (A/B scale) | 805,000 / 1,006,000 = 80% | 81% |
| `adaptive_mixed_1` / `_5` / `_10` / `_50` (smoke scale) | 75% / 74% / 72% / 62% | 67% / 64% / 66% / 52% |
| `adaptive_churn` (A/B scale) | 0 / 9,999 = 0% | 9% |
| `adaptive_cycles`, `many_small_cycles` (smoke scale) | 0% | 8% |

Invalidations by hook (`rc-hybrid`, small):

| workload | H1 create | H2 destroy | H3 attribute | H4 register | H5 store | H6 move/drop | H7 callback | sum |
|---|---|---|---|---|---|---|---|---|
| `adaptive_churn_noalloc` | 1,998 | 3 | 403,999 | 1,999 | 0 | 402,000 | 0 | 809,999 |
| `adaptive_churn` | 19,998 | 10,000 | 39,999 | 19,999 | 0 | 20,000 | 0 | 109,996 |
| `repeat_decrement_phased` N=3000 (all in build/teardown) | 2,998 | 2 | 8,998 | 5,998 | 0 | 6,002 | 0 | 23,998 |

H3 and H6 dominate; H7 never fired. In `noalloc` they come from retargeting `peer` twice per iteration, which does
change edges; nothing here shows they are false positives.

### Metadata cost

| item | bytes |
|---|---|
| production epoch (`Cell<u64>` in TLS) | 8 |
| telemetry state per domain (TLS, `Diag` plus flag, before alignment) | 145 |
| `GraphEpochToken` | 16 |
| debug oracle snapshot (debug builds only, estimate) | 8 per arena in D + 16 per edge in E |

Nothing grows with D or E in release. Observed peak RSS, candidate minus baseline, in single A/B captures: up to
380 KB against before M9b (`op_ref_pop small rc`: -220 KB in the memory capture, +380 KB in the timing capture) and
364 KB against M8 (`noalloc small rc-hybrid`). The sign goes both ways and the run-to-run noise of RSS was not measured;
none of it is attributed to the epoch metadata above. Not isolated, so undetermined: production epoch cost alone, counter cost alone,
timing cost, oracle cost. `SlotTake` shows at most 1.02 (upper bound) on `op_ref_pop`, which includes all of M9b.

### Answers for the owner

1. The epoch follows its contract in the tests and the debug oracle; no missing token in any measured run.
2. Yes, the stable loop does not move the epoch.
3. From 0% to 100% of analyses start from an unchanged graph, depending on the workload (table above).
4. 100% of the stable loop, 81% of `noalloc`, 8-9% of create/destroy churn.
5. H3 (attribute) and H6 (move/drop).
6. Fast path: 0.5-1% on `op_ref_pop`; the hot collecting cell is 3.7% over the pre-M9b base (unresolved against 3%),
   1.7% of it from this PR.
7. See the table above.
8. No significant `SlotTake` regression was measured.
9. Yes for root-only traffic (R-Memo has something to skip there); no for workloads that build and destroy arenas. An
   unchanged analysis is **not** a proven safe skip, and no speed-up was measured.
10. Below.

### Not measured or unresolved

| workload | alloc / policy | baseline | limit | status | stage | retry when |
|---|---|---|---|---|---|---|
| `adaptive_churn_noalloc` | small / tracing | `6bb6f84` | 30 s | TIMEOUT | baseline throughput | M9c-M9f reduce analysis cost |
| `adaptive_scc` | small / rc-hybrid | `6bb6f84` | 30 s | TIMEOUT | baseline throughput | same |
| smoke: `adaptive_chain`, `_fanout`, `_scc`, `_mixed_100`, `repeat_decrement_big_live_graph`, `small_dead_cycle_in_big_graph` (6 cells each), `adaptive_mixed_1/5/10/50` (2 each) | see `cells.md` | none | 20 s | TIMEOUT (44 cells; 212 of 256 ok) | throughput | same |
| M8 comparison beyond `noalloc` off / rc-hybrid | - | `8db36a9` | - | NOT_RUN | - | full accept (#503) |
| isolated cost of epoch, counters, timing, oracle | - | - | - | NOT_RUN | - | a dedicated experiment |
| full 256-cell `accept`, 5 runs, isolated host | all | - | - | NOT_RUN | - | by #503 at the latest |

The entry contract for R-Memo (#500) is in RFC 0008 §9.5.

## M9a (#498): analysis-work telemetry and baseline

    M9a: ACCEPTED AS DIAGNOSTIC BASELINE
    FULL BENCHMARK ACCEPTANCE: BLOCKED / DEFERRED TO M9f
    #394: OPEN

This is **not** an accept pass. The baseline is good enough to start #499; the limits are listed below.

### Final runtime after the bounded fix (commit `447b4ce`)

`libbork_runtime-m9a-final.a`, sha256 `fce69d0f196bf044ddbc7092d3d42959a3d2da12338aa2f817856cfc2f81e3c7`. `WORK` is now
counted only under diagnostics. Targeted A/B against the frozen M9 library: one series of 21 pairs each, pinned to CPU 2,
about 3 minutes in total, raw rows in `final-ab.jsonl.gz`.

| workload | alloc | policy | K / WORK | median | interval | verdict |
|---|---|---|---|---|---|---|
| `adaptive_churn_noalloc` | small | rc-hybrid | 1 / 0 | 0.993 | 0.980-1.000 | PASS |
| `adaptive_churn_noalloc` | small | rc | 1 / 0 | 0.974 | 0.962-0.984 | PASS |
| `adaptive_churn_noalloc` | small | off | 1 / 0 | 1.009 | 0.998-1.016 | PASS |
| `adaptive_scc` | paged | rc | 4096 / 16384 (diagnostic) | 1.036 | 1.023-1.065 | UNRESOLVED |

Limits of these numbers:

- **Only these four cells were measured on the final runtime.** Everything below, including the 256-cell smoke, the other
  A/B cells and the stable-loop variant, was measured on **`8a7d232`** (lib sha256 `01734a83...`) and is historical.
  Those performance numbers must not be quoted for the final runtime.
- `adaptive_scc paged rc` is not a pass: the whole interval is above 1.0. It was 1.107 on `8a7d232`.
- M9's own capture reports `INCOMPLETE(timing_samples)` on the `noalloc` GC cells (more than 1M pauses); M9a's is complete.
- **The Bork compiler is not byte-reproducible** (register allocation differs between builds of one source; `src/` is
  unchanged by M9a). Each A/B invocation measures one build per side. Campaigns now keep their binaries so that resume,
  whose `cell_id` covers the executed binary, measures the same executable.

### Historical baseline (`8a7d232`)

At that commit `adaptive_churn_noalloc small rc-hybrid` was a confirmed 1.046 regression (the reason for the fix above).
The §23.2 minimum base remains incomplete at K=1/WORK=0: `adaptive_fanout` and SCC have only diagnostic K/WORK data.

Provenance and raw rows: [`data/498-m9a/`](data/498-m9a/) (`MANIFEST.txt` has commits and sha256; the host name and home
paths are scrubbed). One compiler binary links all runtime libraries. The host is a shared desktop, not isolated.

### Pinned reruns on `8a7d232` (they supersede the unpinned A/B table below)

The CPU mixes 5.3 GHz (0-3) and 3.5 GHz (4-11) cores. Pinned to CPU 2 (`taskset -c 2`), the M9a/M9a control is 0.994
and intervals shrink to about 1-2%. `adaptive_churn` uses REP=80000 here.

| ratio | workload | alloc | policy | median | interval | series | verdict |
|---|---|---|---|---|---|---|---|
| M9a/M9a (noise) | `adaptive_churn_noalloc` | small | rc | 0.994 | 0.985-1.009 | 1 | PASS |
| M9a/M9 | `adaptive_churn_noalloc` | small | off | 1.007 | 0.999-1.015 | 1 | PASS |
| M9a/M9 | `adaptive_churn_noalloc` | small | rc | 1.012 | 1.000-1.018 | 1 | PASS |
| M9a/M9 | `adaptive_churn_noalloc` | small | rc-hybrid | 1.046 | 1.042-1.053 | 1 | REGRESSION |
| M9a/M9 | `adaptive_churn_noalloc` | paged | off | 0.998 | 0.991-1.011 | 1 | PASS |
| M9a/M9 | `adaptive_churn_noalloc` | paged | rc | 1.028 | 1.018-1.033 | 3 | UNRESOLVED |
| M9a/M9 | `adaptive_churn_noalloc` | paged | rc-hybrid | 1.000 | 0.994-1.010 | 1 | PASS |
| M9a/M9 | `adaptive_churn` | small | off | 1.002 | 1.000-1.010 | 1 | PASS |
| M9a/M9 | `adaptive_churn` | small | rc | 1.024 | 1.015-1.026 | 2 | PASS |
| M9a/M9 | `adaptive_churn` | small | rc-hybrid | 1.019 | 1.017-1.022 | 1 | PASS |
| M9a/M9 | `adaptive_churn` | small | tracing | 1.025 | 1.021-1.033 | 3 | UNRESOLVED |
| M9a/M9 | `adaptive_churn` | paged | off | 0.998 | 0.993-1.002 | 1 | PASS |
| M9a/M9 | `adaptive_churn` | paged | rc | 1.026 | 1.020-1.030 | 2 | PASS |
| M9a/M9 | `adaptive_churn` | paged | rc-hybrid | 1.022 | 1.017-1.029 | 1 | PASS |
| M9a/M9 | `adaptive_churn` | paged | tracing | 1.024 | 1.021-1.026 | 2 | PASS |
| M9a/M8 | `adaptive_churn_noalloc` | small | off | 0.995 | 0.983-1.002 | 1 | PASS |
| M9a/M8 | `adaptive_churn` | small | off | 1.000 | 0.992-1.005 | 1 | PASS |
| M9a/M8 | `adaptive_churn_noalloc` | small | rc | 1.065 | 1.053-1.083 | 1 | REGRESSION |
| M9a/M8 | `adaptive_churn` | small | rc | 1.034 | 1.032-1.039 | 1 | REGRESSION |
| M9a/M8 | `adaptive_churn_noalloc` | small | rc-hybrid | 1.055 | 1.050-1.063 | 1 | REGRESSION |
| M9a/M8 | `adaptive_churn` | small | rc-hybrid | 1.042 | 1.039-1.044 | 1 | REGRESSION |
| M9/M8 | `adaptive_churn_noalloc` | small | off | 0.989 | 0.978-0.996 | 1 | PASS |
| M9/M8 | `adaptive_churn` | small | off | 0.981 | 0.977-0.987 | 1 | PASS |
| M9/M8 | `adaptive_churn_noalloc` | small | rc | 1.035 | 1.024-1.044 | 3 | UNRESOLVED |
| M9/M8 | `adaptive_churn` | small | rc | 1.047 | 1.040-1.051 | 1 | REGRESSION |
| M9/M8 | `adaptive_churn_noalloc` | small | rc-hybrid | 1.015 | 1.007-1.022 | 1 | PASS |
| M9/M8 | `adaptive_churn` | small | rc-hybrid | 1.032 | 1.029-1.040 | 3 | UNRESOLVED |
| M9a/M9, K=4096 WORK=16384 | `adaptive_fanout` | small | rc | 1.002 | 0.981-1.020 | 1 | PASS |
| M9a/M9, K=4096 WORK=16384 | `adaptive_fanout` | paged | rc | 1.037 | 1.014-1.049 | 3 | UNRESOLVED |
| M9a/M9, K=4096 WORK=16384 | `adaptive_scc` | small | rc | 1.005 | 0.995-1.019 | 2 | PASS |
| M9a/M9, K=4096 WORK=16384 | `adaptive_scc` | paged | rc | 1.107 | 1.082-1.125 | 1 | REGRESSION |

- **1/0 gate, M9a vs M9, at `8a7d232`:** all `off` cells passed. `noalloc small rc-hybrid` was a confirmed regression
  (1.046), and two cells sat just under 3% unresolved. GC cells that passed were typically 1-3% slower than M9.
- **Against M8:** part of the cumulative cost is already in M9 (`churn small rc` 1.047).
- **Diagnostic K=4096/WORK=16384:** `adaptive_scc paged rc` is 1.107x of M9 while `small rc` is 1.005. Not investigated.

One-run probes of the large graphs (`rc`, M9 / M9a): `adaptive_fanout` 103 / 106 s at 256/64 and 0.45 / 0.44 s at
4096/16384; `adaptive_scc` both over 120 s at 256/64 and 1.53 / 1.57 s at 4096/16384.

Stable-loop variant at other settings (`small`; N=10000 is a single run; K=1/WORK=0 where shown):

| policy | N | REP | K | WORK | build ms | loop ms | loop analyses |
|---|---|---|---|---|---|---|---|
| rc | 3000 | 5000 | 256 | 64 | 65 | 37 | 156 |
| rc | 3000 | 5000 | 4096 | 16384 | 7 | 2 | 2 |
| rc | 10000 | 1000 | 1 | 0 | 20283 | 1817 | 2000 |
| rc-hybrid | 3000 | 5000 | 256 | 64 | 52 | 32 | 156 |
| rc-hybrid | 3000 | 5000 | 4096 | 16384 | 6 | 2 | 2 |
| rc-hybrid | 10000 | 1000 | 1 | 0 | 16883 | 1537 | 2000 |
| tracing | 3000 | 5000 | 256 | 64 | 38 | 21 | 156 |
| tracing | 3000 | 5000 | 4096 | 16384 | 5 | 2 | 2 |
| tracing | 10000 | 1000 | 1 | 0 | 11667 | 989 | 2000 |

### Contract for later stages (#500, #501)

The harness asserts three equalities that describe **today's collector and the M9a fixture**, not the telemetry itself:

    analyses == collections            (`validate_work`; `pause_n == collections` in `validate_timing`)
    members  == analyses * V           (`check_stable`)
    edges    == analyses * E           (`check_stable`)

Keep them until the optimisation that breaks them lands, then change them in the same PR:

- **#500 (R-Memo)** must report `collections`, `actual_analyses`, `certified_noop` and `skipped_polls` separately. A
  certified no-op is not an analysis of the graph and must not be booked as one. Timing coverage must be defined over
  the new set of events.
- **#501 (candidate pruning)** must report `original_seeds`, `pruned_seeds`, `actual_visited_members` and
  `actual_visited_edges` separately. Fixture validation must distinguish a stable graph structure (live arenas, no
  creation or destruction) from the amount of work actually done on it.

### Telemetry added

- Work is counted only when something reports it: `BORK_ARENA_STATS`, `BORK_ARENA_SNAPSHOT_ON` or
  `BORK_ADAPTIVE_GC_TIMING`. A plain run skips the update.
- `bork gc work:` per analysis kind (cumulative, on exit and at snapshot markers): analyses, empty and no-garbage
  analyses, seeds, members, edges, registry entries, visited slots, enum entries. Counters saturate and report
  `INCOMPLETE(work_counter_overflow)`.
- `bork gc timing-work:` (timing on): analysis and destroy time, and whether the analysed *set of arenas* was seen before.
  The identity is a 128-bit order-independent fingerprint plus size. A revisit says nothing about edges or roots and is
  **not** evidence that the analysis could be skipped.
- Pauses are an exact `value -> count` histogram, so more than 1M samples stay exact. The 1M cap now limits distinct
  values. `BTreeMap` was kept after a throwaway 1M-sample comparison with `Vec` and `HashMap` (5-45 ns per sample on
  clustered inputs, 183 ns when almost all values are distinct).

### Instrumentation overhead found and reduced

The first implementation was 1.065-1.077x of M9 on `adaptive_churn_noalloc` (`rc`). The fingerprint had doubled `Stats`,
which `poll` copies through the stack, and the counters were copied in and out of a `Cell` per collection. After the fix,
`perf stat` cycles on that workload went from +5.7% to +1.4% of M9. Wall-clock ratios below are still above that.

### A/B M9 vs M9a, timing off (21 alternating pairs; ratio = M9a / M9; interval = 6th..16th order statistic, ~97.3%)

| workload | alloc | policy | median ratio | interval | verdict |
|---|---|---|---|---|---|
| `adaptive_churn_noalloc` | small | tracing | - | - | NOT_RUN(campaign_budget) |
| `adaptive_churn_noalloc` | paged | tracing | - | - | NOT_RUN(campaign_budget) |
| `adaptive_churn` | small | off | 0.997 | 0.947-1.022 | PASS |
| `adaptive_churn` | small | rc | 1.010 | 0.988-1.028 | PASS |
| `adaptive_churn` | small | rc-hybrid | 0.989 | 0.974-0.999 | PASS |
| `adaptive_churn` | small | tracing | 0.975 | 0.946-1.021 | PASS |
| `adaptive_churn` | paged | off | 0.957 | 0.849-1.185 | UNRESOLVED |
| `adaptive_churn` | paged | rc | 1.030 | 0.896-1.096 | UNRESOLVED |
| `adaptive_churn` | paged | rc-hybrid | 0.928 | 0.743-1.027 | PASS |
| `adaptive_churn` | paged | tracing | 1.006 | 0.846-1.125 | UNRESOLVED |
| `adaptive_churn_noalloc` | small | off | 0.999 | 0.959-1.049 | UNRESOLVED |
| `adaptive_churn_noalloc` | small | rc | 1.045 | 1.005-1.058 | UNRESOLVED |
| `adaptive_churn_noalloc` | small | rc-hybrid | 1.030 | 1.005-1.079 | UNRESOLVED |
| `adaptive_churn_noalloc` | paged | off | 1.016 | 0.994-1.041 | UNRESOLVED |
| `adaptive_churn_noalloc` | paged | rc | 1.004 | 0.992-1.027 | PASS |
| `adaptive_churn_noalloc` | paged | rc-hybrid | 1.011 | 0.984-1.022 | PASS |
| `last_root_then_idle_loop` | small | off | 0.976 | 0.923-1.049 | UNRESOLVED |
| `last_root_then_idle_loop` | small | rc | 0.985 | 0.942-1.071 | UNRESOLVED |
| `last_root_then_idle_loop` | small | rc-hybrid | 1.009 | 0.988-1.028 | PASS |
| `last_root_then_idle_loop` | small | tracing | 1.001 | 0.942-1.013 | PASS |
| `last_root_then_idle_loop` | paged | off | 0.984 | 0.910-1.035 | UNRESOLVED |
| `last_root_then_idle_loop` | paged | rc | 0.993 | 0.936-1.084 | UNRESOLVED |
| `last_root_then_idle_loop` | paged | rc-hybrid | 0.977 | 0.932-1.017 | PASS |
| `last_root_then_idle_loop` | paged | tracing | 1.025 | 0.975-1.076 | UNRESOLVED |
| `survivors_1000` | small | off | 1.010 | 0.986-1.037 | UNRESOLVED |
| `survivors_1000` | small | rc | 1.022 | 0.993-1.110 | UNRESOLVED |
| `survivors_1000` | small | rc-hybrid | 0.982 | 0.902-1.037 | UNRESOLVED |
| `survivors_1000` | small | tracing | 0.990 | 0.965-1.006 | PASS |
| `survivors_1000` | paged | off | 0.993 | 0.965-1.066 | UNRESOLVED |
| `survivors_1000` | paged | rc | 0.979 | 0.911-1.037 | UNRESOLVED |
| `survivors_1000` | paged | rc-hybrid | 0.990 | 0.960-1.057 | UNRESOLVED |
| `survivors_1000` | paged | tracing | 0.991 | 0.970-1.051 | UNRESOLVED |
| `adaptive_churn_noalloc (repeat)` | small | rc | 1.055 | 1.017-1.067 | UNRESOLVED |

Each row shows the deciding (last) series; earlier unresolved series are kept in the raw rows.

The two `NOT_RUN` cells (`noalloc`, `tracing`) were skipped by the user's decision: one run takes over 28 s.

### Smoke, 256 cells, 1 run, 20 s per process

212 ok, 44 timeouts, no other failure. A timeout means only "longer than 20 s". All are GC policies.

| workload | policies | cells |
|---|---|---|
| `adaptive_chain` | rc, rc-hybrid, tracing | 6 |
| `adaptive_fanout` | rc, rc-hybrid, tracing | 6 |
| `adaptive_mixed_1` | tracing | 2 |
| `adaptive_mixed_10` | tracing | 2 |
| `adaptive_mixed_100` | rc, rc-hybrid, tracing | 6 |
| `adaptive_mixed_5` | tracing | 2 |
| `adaptive_mixed_50` | tracing | 2 |
| `adaptive_scc` | rc, rc-hybrid, tracing | 6 |
| `repeat_decrement_big_live_graph` | rc, rc-hybrid, tracing | 6 |
| `small_dead_cycle_in_big_graph` | rc, rc-hybrid, tracing | 6 |

The cause was not measured for every row. Scaled-down `adaptive_chain` and `adaptive_fanout` (`rc`) grow about 4x per
doubling of N on both M9 and M9a, so for those two the cost is the existing collector's.

### Stable-loop variant (`bench_adaptive/extra/repeat_decrement_phased.bork.in`, K=1, WORK=0, median of 5)

| alloc | policy | N | REP | build ms | loop ms | build members+edges (M) | loop analyses | loop Full | loop members+edges (M) | revisited share |
|---|---|---|---|---|---|---|---|---|---|---|
| small | off | 1000 | 1000 | 3.7 | 0.69 | - | - | - | - | - |
| small | off | 1000 | 5000 | 4.1 | 3.46 | - | - | - | - | - |
| small | off | 3000 | 1000 | 9.9 | 0.73 | - | - | - | - | - |
| small | off | 3000 | 5000 | 9.7 | 3.74 | - | - | - | - | - |
| small | rc | 1000 | 1000 | 167.8 | 131.21 | 7.5 | 2000 | 0 | 6.0 | 100% |
| small | rc | 1000 | 5000 | 179.7 | 659.58 | 7.5 | 10000 | 0 | 30.0 | 100% |
| small | rc | 3000 | 1000 | 1574.7 | 447.36 | 67.5 | 2000 | 0 | 18.0 | 100% |
| small | rc | 3000 | 5000 | 1574.5 | 2244.80 | 67.5 | 10000 | 0 | 90.0 | 100% |
| small | rc-hybrid | 1000 | 1000 | 150.7 | 113.48 | 7.5 | 2000 | 667 | 6.0 | 100% |
| small | rc-hybrid | 1000 | 5000 | 141.3 | 569.54 | 7.5 | 10000 | 3334 | 30.0 | 100% |
| small | rc-hybrid | 3000 | 1000 | 1326.1 | 383.78 | 67.5 | 2000 | 667 | 18.0 | 100% |
| small | rc-hybrid | 3000 | 5000 | 1322.2 | 1926.79 | 67.5 | 10000 | 3334 | 90.0 | 100% |
| small | tracing | 1000 | 1000 | 112.9 | 77.52 | 7.5 | 2000 | 2000 | 6.0 | 100% |
| small | tracing | 1000 | 5000 | 120.7 | 386.87 | 7.5 | 10000 | 10000 | 30.0 | 100% |
| small | tracing | 3000 | 1000 | 927.2 | 245.21 | 67.6 | 2000 | 2000 | 18.0 | 100% |
| small | tracing | 3000 | 5000 | 918.9 | 1226.62 | 67.6 | 10000 | 10000 | 90.0 | 100% |
| paged | off | 1000 | 1000 | 5.7 | 0.67 | - | - | - | - | - |
| paged | off | 1000 | 5000 | 5.5 | 3.43 | - | - | - | - | - |
| paged | off | 3000 | 1000 | 14.7 | 0.74 | - | - | - | - | - |
| paged | off | 3000 | 5000 | 14.8 | 2.19 | - | - | - | - | - |
| paged | rc | 1000 | 1000 | 189.4 | 140.05 | 7.5 | 2000 | 0 | 6.0 | 100% |
| paged | rc | 1000 | 5000 | 194.5 | 704.08 | 7.5 | 10000 | 0 | 30.0 | 100% |
| paged | rc | 3000 | 1000 | 1821.7 | 572.08 | 67.5 | 2000 | 0 | 18.0 | 100% |
| paged | rc | 3000 | 5000 | 1792.9 | 2849.34 | 67.5 | 10000 | 0 | 90.0 | 100% |
| paged | rc-hybrid | 1000 | 1000 | 165.6 | 122.72 | 7.5 | 2000 | 667 | 6.0 | 100% |
| paged | rc-hybrid | 1000 | 5000 | 161.2 | 613.95 | 7.5 | 10000 | 3334 | 30.0 | 100% |
| paged | rc-hybrid | 3000 | 1000 | 1527.1 | 480.73 | 67.5 | 2000 | 667 | 18.0 | 100% |
| paged | rc-hybrid | 3000 | 5000 | 1508.3 | 2367.46 | 67.5 | 10000 | 3334 | 90.0 | 100% |
| paged | tracing | 1000 | 1000 | 130.6 | 89.06 | 7.5 | 2000 | 2000 | 6.0 | 100% |
| paged | tracing | 1000 | 5000 | 123.0 | 443.26 | 7.5 | 10000 | 10000 | 30.0 | 100% |
| paged | tracing | 3000 | 1000 | 1145.1 | 310.02 | 67.6 | 2000 | 2000 | 18.0 | 100% |
| paged | tracing | 3000 | 5000 | 1130.3 | 1546.49 | 67.6 | 10000 | 10000 | 90.0 | 100% |

`build ms` includes process start. What the rows show, for these N and REP only:

- Build work grows about 9x when N grows 3x: quadratic, as hypothesised for K=1.
- The stable loop runs 2 analyses per iteration, each over the whole graph, so work is proportional to REP * N.
- All stable-loop work is on a set already analysed.
- Full visits V = N+1 arenas and E = 2N edges (the plan expected 3N); Incremental visits V = N, E = 2N. The extra arena
  is the one the original workload already counts (`live_at_1002==100001`). Why it contributes no counted edge has not
  been established.

### Not done

- Accept matrix (`--runs 5`, isolated host): not attempted. M8 comparisons beyond the six `small` cells above.
- Timing-on overhead (only single captures in the raw A/B rows), the full N x REP grid (30k and 100k not run), E1 recalibration, 50 ms tuning, 
  RSS-sampling overhead, charts.
- Whether M9 also exceeds 20 s on the timed-out smoke cells (checked only scaled-down for `chain` and `fanout`).

## Status separation (current PR vs historical artifact vs acceptance)

- **Current PR commit**: branch `feat/394-adp-m9` (`.worktrees/394-triggers`), base `8db36a9` (`origin/main`, #393 / PR #496). Review baseline is `ffb1d64`; final review fixes on top of `ffb1d64` seal `accept` mode, move `pause_t0` before `take_work()`, separate `paired-diff` execution status from `resolution`, and enforce benchmark invariants. Issue **#394 remains open**.
- **Historical benchmark artifact**: all measured tables and sha256 hashes below come from commit **`8cea053`** (`8cea05388accd376b2e25ff5df07ed27e83784dc`), **not** from `ffb1d64` or the current PR HEAD. Those historical hashes are kept untouched and must not be read as measurements of current HEAD.
- **Smoke verification**: targeted reduced-scale checks verify frontend, placement, CLI plumbing, negative validation, and modified benchmark paths only. Smoke is **not** acceptance.
- **Calibration results**: E1 grid runs below identify `K=256, WORK=64` as a **calibration candidate**, **not** approved defaults. `gc_config.rs` keeps `DEFAULT_K = 1, DEFAULT_WORK = 0`.
- **Final acceptance matrix**: the full 256-cell `--mode accept --runs 5` matrix (no filters, no `--k`/`--work` overrides, explicit `--expect-k`/`--expect-work`, plus 16 resolved paired-diff checks) has **not** been executed on the current PR HEAD. The historical 256 cells observed on `8cea053` are **not** full acceptance of the current HEAD. Final acceptance and follow-up work are tracked in **#498–#503**.

## Historical benchmark artifact provenance (`8cea053` only)

- Benchmark commit / tree: `8cea05388accd376b2e25ff5df07ed27e83784dc` / `3b57ef8784904ca1c738c3b15c148e3c17ed028a`
- `target/release/bork` sha256 (`8cea053`): `550d99c1bc502a2f47822fb2aed107452906e33aa239bbc2c903d77bfaa02f72`
- `target/release/libbork_runtime.a` sha256 (`8cea053`): `8b00fea1375f34231c36df2ea30f3c6546a5bb87e9975a6963e7eeb7c64354f5`
- Toolchain: `rustc 1.97.1 (8bab26f4f 2026-07-14)`, `Ubuntu clang version 21.1.8 (6ubuntu1)`, LLVM 23 (`llvm-sys 231.0.0`)
- Host: Linux `7.0.0-44-generic` x86_64, AMD Ryzen AI 9 HX 470 w/ Radeon 890M (24 threads), 30 GiB RAM (8.7–10 GiB available during benchmark runs; swap 511 MiB)
- Runtime constants: `BYTES_PER_WORK = 4096`, `CANDIDATE_CAP = 1024`, `HYBRID_BETA = 1`
- Implementation defaults kept in `gc_config.rs`: `K = 1`, `WORK = 0` (pending-driven M6/M7 compatibility; `K=256, WORK=64` is a calibration candidate only)

## Implemented triggers & progress guarantee P (`K >= 1, c = 0`)

- **State (`RuntimeState.trigger`)**: separates pressure work (`alloc_bytes`, `decrements`), policy-accepted generation (`gen_events`, `pending_since`, `gen_t0`), and scheduling state (`safepoints`, `active`).
- **Four triggers** (priority order): `Forced` > `Eager` > `Active` > `Pressure` (`cause_pressure` / `cause_pressure_empty`).
- **Flag publication**: `bork_gc_pending = mode != Off && backward_seen && (eager || has_pending || (work_threshold > 0 && work >= work_threshold))`.
- **Accounting**: `work = alloc_bytes / 4096 + decrements` (bytes summed before division). Dynamic allocations charged only via `with_payload_charged(arena, promo_bytes, f)` in `alloc_internal` and `grow_internal` when `mode != Off && backward_seen && dynamic`; promotions (`Small -> Paged`) charge `block_size(storage_size(size))` (alloc) or `block_size(new)` (grow) without adding historical `allocated_total` from recycled `pool.free` arenas.
- **Progress guarantee P (`K >= 1, c = 0`)**:
  - **P1 (publication)**: with `has_pending` after gate flip, `bork_gc_pending` stays `1` until consumed.
  - **P2 (monotonicity)**: `safepoints - pending_since` is non-decreasing until `take_generation()` consumes the whole generation.
  - **P3 (progress)**: unless `eager`, `force`, or `pressure` collects earlier, the `K`-th counted safepoint activates `active` drain and collects.
  - **P4 (completeness)**: T executes Full (§9.3) and R takes the entire candidate buffer (Theorem R, §9.2); R-hybrid only upgrades to Full.
  - **P5 (pressure before progress)**: if pressure collects `G1` at `SP < K`, all of `G1` (and every arena dead at that moment under CI + TE+) is consumed and destroyed immediately. Events emitted by `destroy_set` enter a new generation `G2` stamped at the current `safepoints` (and if `progress` held simultaneously, `active` was turned on before collection and drains `G2` on the next safepoint). Thus resetting the generation age cannot defer reclaiming the original `ResidualGarbage`.
- **Telemetry & snapshots**: isolated behind `BORK_ADAPTIVE_GC_TIMING=1` (`bork gc timing:`, `MAX_TIMING_SAMPLES = 1_000_000`, reports `INCOMPLETE(timing_samples)` on overflow instead of dropping samples — this cap remains an open issue in **#498**; `TIMING` TLS initialized before `RUNTIME` drop via `touch_timing()`) and `BORK_ARENA_SNAPSHOT_ON` (comma-separated `i64` markers with no spaces; hook in `bork_println_i64`, flushes stdout/stderr, never enters collector; an invalid value aborts the process on the first `bork_println_i64` call). When `timing=true`, `pause_t0` is taken immediately **before** `take_work()` and `take_generation()` (after all locks and preconditions pass): `analysis_ns` covers `take_work`, `take_generation`, `analyze_with`, and `charge`; `destroy_ns` covers all of `destroy_set_timed`; `reclaim_ns` is the Phase 4 payload-reclamation subset of `destroy_ns`; `pause_ns` spans from the start of `take_work` to the end of `destroy_set_timed`. When `timing=false`, zero clock calls are added.
- **Backward lease counters**: `adaptive_backward` and `hidden_backward` tracked in both `Off` and GC-enabled modes on `bork arena meta:`, verified equal to `debug::ledger::counters()`.

## E1 Calibration grid (`tools/bench_adaptive_helper.py`, 5 workloads × 2 allocators × 3 GC policies)

Reference: `K=1, WORK=0`. Grid: `K ∈ {16, 256, 4096} × WORK ∈ {64, 1024, 16384}`. Workloads: `adaptive_churn` (REP=10k), `adaptive_churn_noalloc` (REP=50k), `last_root_then_idle_loop`, `survivors_1000`, `repeat_decrement_big_live_graph` (REP=5k, 15s per-cell timeout guard).

| K | WORK | geo mean vs (1,0) | rlat ok (`rlat_sp <= K`) | churn med | churn RSS | churn p99 | noalloc med | rep_dec med | total colls | timeouts |
|---:|---:|---:|:---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 0 | 1.000 | yes (`sp=1`, 3.8 µs) | 25.6 ms | 3.0 MB | 0.00 ms | 158.3 ms | skipped (`O(N²)`) | 1,084,028 | 0 |
| 16 | 64 | 0.846 | yes (`sp=16`, 5.4 µs) | 24.5 ms | 3.1 MB | 0.01 ms | 104.3 ms | skipped | 101,478 | 0 |
| 16 | 1024 | 0.854 | yes (`sp=16`, 5.9 µs) | 18.4 ms | 3.1 MB | 0.02 ms | 110.6 ms | skipped | 99,768 | 0 |
| 16 | 16384 | 0.840 | yes (`sp=16`, 4.8 µs) | 18.8 ms | 2.9 MB | 0.02 ms | 102.8 ms | skipped | 99,762 | 0 |
| **256** | **64** | **0.793** | **yes (`sp=256`, 7.3 µs)** | **15.2 ms** | **3.0 MB** | **0.01 ms** | **99.4 ms** | timeout | 53,130 | 6 |
| 256 | 1024 | 0.877 | yes (`sp=256`, 5.4 µs) | 20.3 ms | 4.4 MB | 0.12 ms | 127.2 ms | timeout | 6,372 | 6 |
| 256 | 16384 | 0.950 | yes (`sp=256`, 5.6 µs) | 23.6 ms | 5.5 MB | 0.27 ms | 148.1 ms | timeout | 6,252 | 6 |
| 4096 | 64 | 0.896 | yes (`sp=4096`, 62.9 µs) | 20.6 ms | 3.1 MB | 0.01 ms | 142.9 ms | timeout | 53,130 | 6 |
| 4096 | 1024 | 1.008 | yes (`sp=4096`, 66.0 µs) | 22.0 ms | 4.6 MB | 0.52 ms | 152.8 ms | timeout | 3,390 | 6 |
| 4096 | 16384 | 1.090 | yes (`sp=4096`, 70.1 µs) | 41.3 ms | 27.8 MB | 7.25 ms | 120.8 ms | 2,875.7 ms | 1,158 | 0 |

Note: At `K=1, WORK=0`, `adaptive_churn_noalloc` exceeded `MAX_TIMING_SAMPLES = 1,000,000` (`collections = 1,006,001`) and cleanly reported `INCOMPLETE(timing_samples)`. The geometric mean compares only the cells that completed in both `(K, WORK)` and `(1, 0)` (`adaptive_churn`, `adaptive_churn_noalloc`, `last_root_then_idle_loop`, and `survivors_1000` across 2 allocators × 3 GC policies = 24 cells); **`repeat_decrement_big_live_graph` is excluded** from the geometric mean because it was skipped at `(1, 0)` and hit the 15 s guard in 6/6 cells for several candidates. On those 4 covered workloads, `K=256, WORK=64` achieves the lowest relative time (`0.793`, i.e. 20.7% shorter median time than `(1, 0)`), zero churn RSS overhead (`3.0 MB`), `0.01 ms` p99, and `7.3 µs` reclamation latency. Full recalibration including `repeat_decrement_big_live_graph` is tracked in #503. Defaults in `gc_config.rs` were kept at `K=1, WORK=0` pending full 5-run `--mode accept` sign-off on an isolated host (so historical pending-driven tests remain unaffected without pinning).

## Workload matrix verification (historical `8cea053` pass)

At `8cea053`, all 32 workloads (25 primary + 7 helper) passed frontend, placement (`tests/adaptive_publication.rs::bench_workload_placement`), and runtime checks across both allocators (`paged`, `small`) and all 4 policies (`off`, `rc`, `rc-hybrid`, `tracing`) in ad-hoc `--runs 1` invocations with reduced/override scales (no raw JSONL was committed, and the runner at `8cea053` did not yet enforce `expect-*-stdout` or cross-cell `validate-survivors` checks). Subsequent PR #497 review found and fixed two real workload bugs masked by that older runner: `i32` overflow of the steady loop sum at default `REP = 1000000000` in the 8 steady workloads (fixed with `i64`), and off-by-one `expect-*-stdout` headers in `adaptive_mixed_{1,5,10,50}`.

Key verified numbers (single-run calibration pass, `--runs 1`, same pinned artifact):

- **`ref_graph_1m`** (closes RFC 0008 A6 paired 1M run):
  - Paged: `3,859–4,045 ms`, **4,580–4,581 MiB** peak RSS
  - Small: `2,859–2,938 ms`, **501–502 MiB** peak RSS (**1.35× faster, 9.1× less RSS**)
- **`long_cascade`** (1,000,000-arena forward `Strong` chain, iterative worklist):
  - Paged: `2,263–2,329 ms`, **4,659 MiB** peak RSS, `peak_controls = 1,000,004`
  - Small: `1,212–1,226 ms`, **492 MiB** peak RSS (**1.9× faster, 9.5× less RSS**)
- **`many_small_cycles`** (100,000 pairs = 200,000 arenas):
  - Paged Off: `410.5 ms`, `905.3 MiB` RSS; Paged GC: `138.7–157.5 ms`, `22.4–22.8 MiB` RSS (`arenas_destroyed = 200,000`)
  - Small Off: `170.1 ms`, `84.3 MiB` RSS; Small GC: `120.3–142.0 ms`, **5.8 MiB** RSS (`arenas_destroyed = 200,000`)
- **`adaptive_chain`** (N=100,000 cycle): Paged Off `357.5 ms / 456 MiB`, Paged GC `1,011 ms / 459 MiB` (`tracing`), Small GC `587.8 ms / 50.2 MiB` (`tracing`), `arenas_destroyed = 100,000`, `blocked = 0`
- **`adaptive_fanout`** (100,001-arena fanout cycle): Paged GC `601–714 ms`, `arenas_destroyed = 100,001`, `blocked = 0`
- **`adaptive_scc`** (N=100,000 SCC): Paged GC `1,296–2,583 ms`, Small GC `1,036–1,500 ms`, `arenas_destroyed = 100,000`, `blocked = 0`
- **`adaptive_cycles`** (5 × 10,000 pairs): Paged Off `250.1 ms / 453 MiB`, Small GC `60.1–80.8 ms / 5.6–5.9 MiB`, `arenas_destroyed = 100,000`, `blocked = 0`
- **`adaptive_churn_noalloc`**: `allocated_bytes` unchanged between markers `1001` and `1002` (`112,128 -> 112,128`, `delta = 0`) across both allocators and all policies
- **`adaptive_large_group_retention`**: `live_dynamic_bytes = 400,072 >= 400,000` on both markers `1001` and `1002`
- **`last_root_then_idle_loop`** (all 6 GC cells, `K=1, WORK=0`): `prev_left_pending = 0`, `first_gen_events = 1`, `first_destroyed = 2`, `coll_before_first_destroy = 3`, `rlat_sp = 1 <= K`, `rlat_ns = 2.91–3.57 µs`
- **`repeat_decrement_big_live_graph`** & **`small_dead_cycle_in_big_graph`**: `live_at_1002 == 100,001` (100,000 live SCC nodes + 1 `Vec` holder); `small_dead_cycle_in_big_graph` reports `first_destroyed = 2`
- **`survivors` deltas** (workload minus control at marker `1001`, `N ∈ {1, 1000, 10000}`):
  - `live_dynamic_arenas = N`
  - Small: `dynamic_small = 10N`, `dynamic_paged = 0`, `class_live_bytes = 16N`
  - Paged: `dynamic_paged = 10N`

## Paired differential microbenchmarks (21 alternating pairs, `L = 100,000`, `K = 4096, WORK = 16384`)

| Pair | Allocator | Policy | Median (ns) | 6th–16th CI (ns) | Min–Max (ns) | Note |
|---|---|---|---:|---:|---:|---|
| `alloc_ref_lifecycle_ns_diff` | paged | off | 407.4 | [384.7, 525.6] | [298.9, 779.3] | full lifecycle |
| `alloc_ref_lifecycle_ns_diff` | paged | rc | 407.7 | [387.1, 435.8] | [302.7, 457.1] | full lifecycle |
| `alloc_ref_lifecycle_ns_diff` | paged | rc-hybrid | 408.2 | [348.3, 579.6] | [320.0, 641.4] | full lifecycle |
| `alloc_ref_lifecycle_ns_diff` | paged | tracing | 466.4 | [401.1, 611.8] | [347.8, 638.1] | full lifecycle |
| `alloc_ref_lifecycle_ns_diff` | small | off | 399.0 | [364.9, 419.3] | [323.4, 546.1] | full lifecycle |
| `alloc_ref_lifecycle_ns_diff` | small | rc | 404.4 | [382.2, 423.8] | [306.6, 542.3] | full lifecycle |
| `alloc_ref_lifecycle_ns_diff` | small | rc-hybrid | 413.4 | [401.0, 429.0] | [339.9, 533.3] | full lifecycle |
| `alloc_ref_lifecycle_ns_diff` | small | tracing | 421.5 | [337.6, 435.2] | [303.2, 582.9] | full lifecycle |
| `ref_update_ns_diff` | paged | off | 12.1 | [-12.4, 87.2] | [-42.7, 101.9] | unresolved (spans 0) |
| `ref_update_ns_diff` | paged | rc | 42.3 | [1.7, 83.0] | [-21.1, 157.5] | resolved |
| `ref_update_ns_diff` | paged | rc-hybrid | 13.3 | [-0.3, 84.2] | [-19.8, 113.8] | unresolved (spans 0) |
| `ref_update_ns_diff` | paged | tracing | -1.1 | [-11.5, 90.8] | [-30.4, 96.5] | unresolved (spans 0) |
| `ref_update_ns_diff` | small | off | 10.6 | [-15.1, 77.1] | [-54.2, 119.2] | unresolved (spans 0) |
| `ref_update_ns_diff` | small | rc | 53.9 | [9.4, 96.3] | [-31.6, 125.3] | resolved |
| `ref_update_ns_diff` | small | rc-hybrid | 65.6 | [37.1, 99.2] | [-14.1, 163.7] | resolved |
| `ref_update_ns_diff` | small | tracing | 28.5 | [1.4, 86.8] | [-43.3, 120.3] | resolved |

Reproduction commands (`L = 100000`, `K = 4096`, `WORK = 16384`; `bench_adaptive.sh` does not invoke `paired-diff` directly):

```sh
L=100000
for name in op_alloc op_alloc_ctl op_ref_update op_ref_ctl; do
  sed -e "s/@L@/$L/g" "tools/bench_adaptive/${name}.bork.in" > "/tmp/${name}.bork"
  BORK_RUNTIME_LIB=target/release/libbork_runtime.a target/release/bork build -o "/tmp/${name}" "/tmp/${name}.bork"
done
for alloc in paged small; do
  for policy in off rc rc-hybrid tracing; do
    python3 tools/bench_adaptive_helper.py paired-diff \
      --name alloc_ref_lifecycle_ns_diff --op-bin /tmp/op_alloc --ctl-bin /tmp/op_alloc_ctl \
      --alloc "$alloc" --policy "$policy" --denom "$L" --expect-stdout "$L" --k 4096 --work 16384
    python3 tools/bench_adaptive_helper.py paired-diff \
      --name ref_update_ns_diff --op-bin /tmp/op_ref_update --ctl-bin /tmp/op_ref_ctl \
      --alloc "$alloc" --policy "$policy" --denom "$((2 * L))" --expect-stdout "$L" --k 4096 --work 16384
  done
done
```

## Sealed acceptance harness (`tools/bench_adaptive.sh` & `tools/bench_adaptive_helper.py`)

- `accept` mode requires explicit `--expect-k` (strict decimal `u64 >= 1`) and `--expect-work` (strict decimal `u64 >= 0`), forbids filters and `--k`/`--work` overrides, verifies `tools/bench_adaptive/manifest.txt` matches the 32 `.bork.in` files on disk, runs all 256 cells (`32 × 2 × 4`), validates `survivors` domain deltas (`validate-survivors`), runs the 16 paired differential checks with bounded scale retry (`paired-diff-retry`, reporting `INCOMPLETE(unresolved)` if still spanning zero), and runs `validate-accept` checking exact Cartesian coverage, uniqueness, absence of unknown cells, valid statuses, absence of `INCOMPLETE`, runtime defaults, `memory`/`timing` config consistency, `blocked == 0`, collection cause sum, `WORK=0` rollback invariants, metric completeness, steady markers, backward lease counters, and pre/post/header/row artifact sha256 hashes.
- `paired-diff` separates `execution_status` (`ok` or `FAIL(...)`) from `resolution` (`resolved` or `unresolved`), keeps raw 21-pair timings and diffs, never clamps negative values to zero, and treats any 6th–16th order-statistic interval spanning or touching zero as `INCOMPLETE(unresolved)` (non-zero exit).

## Smoke verification

- Current PR smoke verification covers `bash -n tools/bench_adaptive.sh`, `python3 tools/test_bench_adaptive_helper.py` (negative and regression tests for `accept`, `paired-diff`, `paired-diff-retry`, `validate-survivors`, and harness invariants), targeted `bench_adaptive.sh --mode smoke` runs on modified paths, and the runtime/workspace test suites. Smoke uses reduced scales (`REP=20`, `L=1000`, etc.) and is not acceptance.

## Limitations & remaining work (`#498–#503`)

- The historical 256 cells executed on `8cea053` are **not** full acceptance of the current PR HEAD. A full 5-run `--mode accept --runs 5 --expect-k K --expect-work W` run (with no filters or overrides, plus resolved `paired-diff-retry` results) has **not** been executed on current HEAD.
- `K=256, WORK=64` is a **calibration candidate**, not approved defaults (`gc_config.rs` remains `DEFAULT_K = 1, DEFAULT_WORK = 0`).
- `repeat_decrement_big_live_graph` did **not** participate in the full geometric mean comparison; 6 of its cells hit the 15 s timeout limit for several `(K, WORK)` candidates.
- The `MAX_TIMING_SAMPLES = 1_000_000` cap (`INCOMPLETE(timing_samples)` at `K=1, WORK=0` on `adaptive_churn_noalloc`) remains open in **#498**.
- `adaptive_large_group_retention` currently uses `Small -> Ref<Big>` (two linked dynamic arenas retaining `400,072 >= 400,000` live dynamic bytes); that test does **not** prove single shared-arena colocation behavior, which awaits planner group sharing.
- `ref_update_ns_diff` intervals spanning zero at `L = 100,000` are reported honestly as `unresolved` (`INCOMPLETE(unresolved)` in sealed `accept` mode); `paired-diff-retry` scales both workload and control up to an explicit cap on an isolated host during final acceptance.
- Fast-path M8 vs M9 A/B regression comparison (<= 3% throughput gate) remains required before sign-off.
- Graph Epoch (**#499**), R-Memo (**#500**), root reachability pruning (**#501**), local liveness certificates (**#502**), and final calibration (**#503**) are explicitly out of scope for PR #497.
