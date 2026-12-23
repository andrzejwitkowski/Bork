# #517 M0: definitions and gates, written before the first measurement

Base: ac843e5 (tree 54c8e8a). Archive under test: the one `build.rs` compiles and `bork build` links (`rustc --crate-type staticlib -C opt-level=2`), not the one of `cargo build --release`.
Numbers of the earlier scratchpad are hypotheses; none of them is reused.

**Units.** *Run*: one process. *Artifact*: one linked file. *Layout*: one placement of the code. The unit of every interval is the layout, never the run.
- *Runtime layouts*: rust-lld `--shuffle-sections=.text*=SEED`, seeds 1.. . The same seed on archives with different sections is **not** the same layout, so such variants are independent samples. Same sections: paired by seed.
- *Program layouts*: a block of 0, 16, .. 176 unused bytes before the program's code, GNU ld, 12 placements, paired.
- *Standard link*: what `bork build` does (clang, GNU ld). Reported apart; a shuffled layout does not replace it.

**Object.** One object per program, taken from `bork build` once and linked with every archive, so a runtime variant never changes the program and the other way round.

**Measure.** Primary: wall time (`duration_time`). Beside it user cycles, instructions, L1I, iTLB and branch misses, all in one group that must run 100% of the time. Front-end stalls in a run of their own. Not available: `UNAVAILABLE`.
CPU 2, one process at a time, order of the artifacts shuffled in every round, 1 warm-up round discarded. A layout is the median of its runs.

**Spread** of a cell = (q90 - q10) / median over the medians of its layouts. max/min - 1 is printed beside it. Noise between runs of one file is reported apart.

**Rejected runs** (repeated, at most 3 times, counted): wrong exit code or output, a counter that was multiplexed, the sibling thread (CPU 14) busy for more than 20% of the run. Less than 3 GiB available: stop, `BLOCKED`.

**Sizes.** Noise audit: 2 programs. Screening: 8 layouts x 3 runs, 4 cells (`op_ref_update` rc, `adaptive_churn` rc, `arena_baseline`, `sort_loop`). Confirmation: 21 layouts x 5 runs, only for what survives. Not extended after the result is seen.
Budget: 90 minutes of measuring in all; past it the rest is `NOT_RUN`.

**Qualifying cells** (small allocator, default K/WORK 1/0): `op_ref_update` off, rc, rc-hybrid, tracing; `op_ref_pop` rc; `adaptive_churn` rc, rc-hybrid; `adaptive_churn_noalloc` rc, rc-hybrid; `adaptive_fanout` rc; `repeat_decrement_phased` rc;
`adaptive_scc` rc; `dynamic_vec_phased` rc, tracing; `http_read_dynamic`, `http_cycle_dynamic`, `http_write_dynamic` rc; `arena_baseline`, `sort_loop`; two generated programs, *smallfns* (many small functions) and *bigcode* (hot code larger than the L1I).

**PGO aggregate.** Geometric mean of the time ratios of the qualifying cells that spend their time in the runtime (all but the last four), equal weights.

**Training** (PGO, ordering, BOLT): `adaptive_cycles`, `adaptive_mixed_1`, `_50`, `_100`, `weak_observation_heavy`, `many_small_cycles`, each under off, rc, rc-hybrid and tracing. Every profile is weighted so that all have the same sum of counters (integer weight, capped at 100).
Each archive is trained with its own instrumented twin. No qualifying program is used.
*Changed before any measurement:* `adaptive_mixed_*` train with N=3000, because `tracing` is quadratic in them and does not finish at 100,000.

**What M0 decides** (potential, not acceptance; acceptance is section 11 of the plan):
- align: spread at least halved in a sensitive cell, upper 95% of the time ratio at most 1.03 in every cell against the **mean of the placements** and against the standard link, `.text` at most +10%.
- CGU=1: B against A. PGO: D against B and C against A; worth M2 if the aggregate is at least 3% better than the best variant without PGO and no cell is confirmed worse than 1.03.
- Verdict per cell: upper bound <= 1.03 PASS; lower bound > 1.03 FAIL; otherwise UNRESOLVED.
- LLD order and BOLT: a first look only (3 cells); the study is M3.
