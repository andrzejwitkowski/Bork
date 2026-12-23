# #502 M2: the truncated closure in the runtime

    CORRECTNESS: all checks pass
    GATE (3%): `op_ref_update` under rc and rc-hybrid is UNRESOLVED on the benchmark archive; every other cell passes
    RECOMMENDATION: KEEP WITH EXPLICIT EXCEPTION. The exception needs the approval of the owner; #517 and #503 settle it
    FORMAL ACCEPTANCE: NOT_RUN (#503)

Production code, commit `fin` in `MANIFEST.txt`, against de6f979. Results of the model and of the throwaway prototypes are in `../m1` and `../m0` and are not repeated here. Shared desktop, one measured process at a time on one core.

## 1. What changed in the runtime

- `analyze` does not enter an arena with a root of its own (S > U) and does not count the lease onto it (RFC 0008 §9.7, Theorem F). Allowed only by the `tracked` of `collect_once`: the ordinary poll, forced, `EAGER`, `tracing` and a due `Full` visit everything.
- An arena that an edge finds is looked up once, not twice. This is correct on its own: the analysis holds one shared borrow of the table, so both lookups gave the same answer.
- Two counters in `bork gc prune:` (`boundary_tests`, `boundary_stops`), schema 9. No field in `ArenaControl` (64 bytes), no hook, no ABI change, no new default.

## 2. Correctness

- All 377 earlier unit tests pass with their expectations untouched, among them the two that failed with the ungated prototype. 16 new ones. Debug and release 393 of 393; `debug-runtime` 457 of 457. Integration tests with the lease ledger and oracle, and `trigger_safepoint`, `adaptive_publication`, `safepoint_gate`: pass.
- The `Full` oracle now also checks each arena a closure stopped at. 144 program cells under it (24 programs, rc, rc-hybrid, tracing, 1/0 and 256/64): no failure.
- 1200 random batches: the truncated analysis reports the same arenas in the same order as the whole closure and the same set as `Full`. `Full` shares its code with what is tested, so it is itself compared with a model that knows only the edges and roots of the test. 480 random programs with and without truncation: the same arenas at the same poll, the same pending generation, its age and the trigger state.
- A certificate taken from a truncated analysis is tested against later changes behind the boundary: lost root, dropped edge, added edge, new arena.
- rc-hybrid: fewer sampled `Full`s run, and nothing else differs. A dead cycle waits exactly K counted polls (K = 1 and 3), and a due `Full` runs over all of D.
- 12 mutations, all detected (`mutations.txt`).

## 3. Gain, and what it comes from

Whole programs, N=3000, 300 requests, rc 1/0, candidate / base; one series of 21 pairs each. *Lookup* is a control build that never truncates.

| program | total | lookup alone | truncation and its tests |
|---|---|---|---|
| dead cycle onto a lexical cache | **0.113** | 0.957 | 0.119 |
| dead cycle onto a dynamic cache | 0.509 | 0.966 | 0.549 |
| the same, a write in every request | 0.530 | 0.947 | 0.557 |
| dynamic `Vec` of #512 | 0.898 | 0.954 | 0.941 |
| read of a dynamic cache (nothing to stop at) | 0.982 | 0.969 | 1.011 |
| reference to a dynamic cache (nothing to stop at) | 0.968 | 0.960 | 1.010 |

So testing boundaries costs about 1% of a program that only analyses, and the saved lookup, which is no merit of variant A, pays for it. In rc-hybrid the first two are 0.077 and 0.517.

*Scaling* (`scale.txt`; another process ran beside part of it, so times are indicative, counts exact). Lexical cache, rc 1/0, per request: 4 arenas and edges at every N, against 3N in the base; at N=100,000 0.004 ms against 25 ms. Dynamic cache: half the work, still linear in N.
Longest pause at N=100,000: 70 ms in both, one analysis of the whole graph at the end. Peak RSS unchanged within 1 MB up to N=10,000, 58 against 64 MB at 100,000.

## 4. The gate

**One series of `ab` is not enough.** The harness links the program anew for each series, and whole series differ, presumably by where the program lands in memory: the same two archives gave 0.949 to 1.048 (`op_ref_update`) and 0.876 to 1.099 (`adaptive_churn`). The interval of a single series does not
contain this. Cells near the gate were therefore brought to 16 series; the number was fixed after the first four, before the rest. The unit is the series (`series.py`). Cells with one or two series have no meaningful interval.

| cell | series | mean | 95% | verdict |
|---|---|---|---|---|
| `op_ref_update` rc | 16 | 1.025 | 1.013-1.033 | **UNRESOLVED** |
| `op_ref_update` rc-hybrid | 16 | 1.020 | 1.003-1.034 | **UNRESOLVED** |
| `adaptive_churn` rc / rc-hybrid / tracing | 16 each | 1.005 / 1.006 / 0.996 | up to 1.024 | PASS |
| `dynamic_vec_phased` tracing | 16 | 1.027 | 1.026-1.029 | PASS, a real cost just below the gate |
| `adaptive_churn_noalloc` tracing | 16 | 1.020 | 1.017-1.023 | PASS |
| `http_read_dynamic` tracing | see `series.txt` | 1.02 | up to 1.026 | PASS |
| Off and pre-gate: `op_ref_update`, `op_ref_pop`, `arena_baseline`, `noalloc`, `churn` | 2-4 each | 0.993-1.004 | - | PASS |

**`op_ref_update` in detail.** Two archives have to be kept apart. The campaigns of M9, this one included, use the archive of `cargo build --release` (opt-level 3), the *benchmark archive*. `bork build` links the one that `build.rs` compiles with
`rustc -C opt-level=2`, the *shipped archive*. They are different binaries. An earlier version of this report said that users get the measured order of functions; that was wrong.

*1. The program as linked*, 16 series each, number fixed before measuring (`series.txt`, `shipped-archive.txt`):

| archive | rc | rc-hybrid |
|---|---|---|
| benchmark (this is the gate) | 1.025, 1.013-1.033, **UNRESOLVED** | 1.020, 1.003-1.034, **UNRESOLVED** |
| shipped | 0.993, 0.990-0.997 | 0.999, 0.993-1.004 |

The second row was measured after the first was known. It is reported beside the gate and does not replace it. The base against itself, 16 series, gives 0.993, 0.976-1.006, with single series from 0.899 to 1.039.

*2. Functions in 40 random orders*, benchmark archive, diagnostic only (`shuffle.sh`, `shuffle.txt`):

| cell | mean over 40 orders | 95% |
|---|---|---|
| `op_ref_update` rc / rc-hybrid | 1.008 / 1.006 | up to 1.017 / 1.014 |
| `op_ref_update` off / tracing | 1.001 / 1.011 | up to 1.006 / 1.019 |
| `adaptive_churn` rc / rc-hybrid | 1.005 / 1.004 | up to 1.010 / 1.009 |
| `adaptive_churn_noalloc` rc | 1.006 | up to 1.015 |

*3-5. Counters*, program as linked, candidate / base, medians of 11 rounds (`counters.txt`):

| | benchmark rc | benchmark rc-hybrid | shipped rc | shipped rc-hybrid |
|---|---|---|---|---|
| retired instructions | 1.0000 | 1.0000 | 1.0000 | 1.0000 |
| cycles | 1.023 | 1.027 | 1.001 | 0.997 |
| L1 instruction cache misses | 1.78 | 1.83 | 0.64 | 0.64 |

iTLB misses, front-end stalls and branch misses are in the file. Branch misses vary by more than a factor of two between runs of one binary, so they show nothing here.

*6. Facts and hypotheses.*
- Fact: the loop never reaches an analysis, and the number of instructions is equal.
- Fact: 47 store, retain, release, move, drop, registration and pruning functions have the same instructions as in the base, in both archives; two of them differ in the offset of a thread-local by 16 bytes (`hot-code.txt`). There is no sign of an algorithmic regression.
- Fact: the sign of the difference depends on the archive and on the order of functions.
- Hypothesis: the larger analysis moves groups of hot functions against each other, and they compete for the instruction cache. The misses change in the same direction as the cycles in the benchmark archive. That is no proof that they are the only cause: alignment, iTLB, branch prediction and the rest of the
  front end were not separated.

**`dynamic_vec_phased` under tracing** (1.027; 1.026 on the shipped archive, 4 series) is a **real cost of instructions**: +2.3% and +2.2% instructions, +2.0 to +2.7% cycles, on both archives. The control build that never truncates has the same +2.3%, so it comes from the single lookup, not from the boundary:
a `Full` finds no new arena and gains nothing from it, but runs through the larger closure. It is below the gate. The single lookup changes no decision under any policy: the table is borrowed for the whole analysis, and the checks of state and mode still run when the arena is visited.

`arena_baseline` showed 1.095 for an earlier version. Over 12 placements of the program's code it was 1.001 and 0.998, while the base alone varies by 20%; the final version shows 1.000.

**Versions tried** (`ab-earlier-versions.jsonl.gz`, `layout.txt`, `runtime-layout.txt`, `shuffle-earlier-versions.txt`). Three real costs were found and removed: a pass over the candidates before the visit (`tracing` +3.9% cycles); the counters carried through the result of an analysis; a new variant of `Batch`,
which changed what every poll returns (6 instructions). Two attempts did not help and are not in the code: marking `analyze` cold, and keeping the counters in `PruneStats`, which also broke the expectation of an existing test.

**Cumulative against M8 (8db36a9)**, 1 series each: `op_ref_update` 0.873 (rc), `adaptive_churn_noalloc` 0.615, `op_ref_pop` 0.987, `arena_baseline` 0.989, Off 0.956 and 0.992. **`adaptive_churn` 1.084 (rc) and 1.083 (rc-hybrid): over the gate, and it was before #502** (base against M8: 1.090 and 1.059). That is a matter for #503.

## 5. Not done

The full matrix, calibration and `accept` (#503); a million arenas; an isolated host and a controlled code layout (#517), which together would settle `op_ref_update`; the `op_ref_pop` Off cell against M8 (M8 does not report the gate state the harness asks for).

## 6. Reproduce

`campaign.sh`, `series.py`, `shuffle.sh`, `layout.sh`, `scale.py`, `mutate.py`; each says what it needs. Archives and compiler: `MANIFEST.txt`.
