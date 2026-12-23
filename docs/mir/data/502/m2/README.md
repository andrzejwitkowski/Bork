# #502 M2: the truncated closure in the runtime

    CORRECTNESS: all checks pass
    GATE (3%): NOT MET. `op_ref_update` under rc and rc-hybrid is UNRESOLVED, every other cell passes
    DECISION: REWORK until the owner decides. No pull request was opened, nothing was merged
    FORMAL ACCEPTANCE: NOT_RUN (#503)

Production code, commit `fin` in `MANIFEST.txt`, against de6f979. Results of the model and of the throwaway prototypes are in `../m1` and `../m0` and are not repeated here. Shared desktop, one measured process at a time on one core.

## 1. What changed in the runtime

- `analyze` does not enter an arena with a root of its own (S > U) and does not count the lease onto it (RFC 0008 §9.7, Theorem F). Allowed only by the `tracked` of `collect_once`: the ordinary poll, forced, `EAGER`, `tracing` and a due `Full` visit everything.
- An arena that an edge finds is looked up once, not twice. This is correct on its own: the analysis holds one shared borrow of the table, so both lookups gave the same answer.
- Two counters in `bork gc prune:` (`boundary_tests`, `boundary_stops`), schema 9. No field in `ArenaControl` (64 bytes), no hook, no ABI change, no new default.

## 2. Correctness

- All 377 earlier unit tests pass with their expectations untouched, among them the two that failed with the ungated prototype. 16 new ones. Debug and release 393 of 393; `debug-runtime` 457 of 457. Integration tests with the lease ledger and oracle, and `trigger_safepoint`, `adaptive_publication`, `safepoint_gate`: pass.
- The `Full` oracle now also checks each arena a closure stopped at. 144 program cells under it (24 programs, rc, rc-hybrid, tracing, 1/0 and 256/64): no failure.
- 1200 random batches: the truncated analysis reports the same arenas in the same order as the whole closure and the same set as `Full`. 480 random programs with and without truncation: the same arenas at the same poll, the same pending generation, its age and the trigger state.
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

**One series of `ab` is not enough.** The harness links the program anew for each series, and where it lands moves the whole series: the same two archives gave 0.949 to 1.048 (`op_ref_update`) and 0.876 to 1.099 (`adaptive_churn`). The interval of a single series does not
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

**What is known about `op_ref_update`.** Its loop never reaches an analysis, and it executes the same number of instructions as the base (1.00000). It differs in misses of the instruction cache: the analysis grew by about 1.3 KB and moved the store and release code against the poll code.
With the functions linked in 40 random orders (`shuffle.sh`), which takes that away, the candidate is at:

| cell | mean over 40 orders | 95% |
|---|---|---|
| `op_ref_update` rc / rc-hybrid | 1.008 / 1.006 | up to 1.017 / 1.014 |
| `op_ref_update` off / tracing | 1.001 / 1.011 | up to 1.006 / 1.019 |
| `adaptive_churn` rc / rc-hybrid | 1.005 / 1.004 | up to 1.010 / 1.009 |
| `adaptive_churn_noalloc` rc | 1.006 | up to 1.015 |

All are below 3%. But the gate is defined on the artifact as it is linked, and users get that order, so this explains the result and does not replace it.

`arena_baseline` showed 1.095 for an earlier version. Over 12 placements of the program's code it was 1.001 and 0.998, while the base alone varies by 20%; the final version shows 1.000.

**Versions tried** (`ab-earlier-versions.jsonl.gz`, `layout.txt`, `runtime-layout.txt`, `shuffle-earlier-versions.txt`). Three real costs were found and removed: a pass over the candidates before the visit (`tracing` +3.9% cycles); the counters carried through the result of an analysis; a new variant of `Batch`,
which changed what every poll returns (6 instructions). Two attempts did not help and are not in the code: marking `analyze` cold, and keeping the counters in `PruneStats`, which also broke the expectation of an existing test.

**Cumulative against M8 (8db36a9)**, 1 series each: `op_ref_update` 0.873 (rc), `adaptive_churn_noalloc` 0.615, `op_ref_pop` 0.987, `arena_baseline` 0.989, Off 0.956 and 0.992. **`adaptive_churn` 1.084 (rc) and 1.083 (rc-hybrid): over the gate, and it was before #502** (base against M8: 1.090 and 1.059). That is a matter for #503.

## 5. Not done

Pull request, review and CI; the full matrix, calibration and `accept` (#503); a million arenas; an isolated host, which is what would settle `op_ref_update`; the `op_ref_pop` Off cell against M8 (M8 does not report the gate state the harness asks for).

## 6. Reproduce

`campaign.sh`, `series.py`, `shuffle.sh`, `layout.sh`, `scale.py`, `mutate.py`; each says what it needs. Archives and compiler: `MANIFEST.txt`.
