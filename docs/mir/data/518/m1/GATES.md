# #518, final targeted qualification of M1: written before its first measurement

**Archives**, all built as `build.rs` does, layout `none`:
- `A` bb07167, before #518. `AB` e25aecf, with M1a and M1b. `M1` the runtime of 91805a0, with M1c: the finished M1.
- `D` = M1 with the cheap hash of M0 (splitmix64, a random seed per map) in all maps keyed by `ArenaId`. A throwaway build, only to see what M2 could still gain.

**Questions and their comparisons.**
1. The whole of M1: `M1/A`.
2. The marginal cost of M1c: `M1/AB`, so that the sum cannot hide a loss.
3. What M2 could add to the finished M1: `D/M1`.

**Gates**, those of `../m0/GATES.md`, unchanged. Per cell: upper bound <= 1.03 PASS, lower bound > 1.03 FAIL, else UNRESOLVED. A cell FAILs if it FAILs on copies or on placements; `adaptive_fanout` alone is decided by its placements.
An UNRESOLVED cell does not stop a KEEP, but it is listed by name and stays UNRESOLVED.
- M1 is KEEP if the aggregate `M1/A` is at most 0.97 with its upper bound and no cell of `M1/A` or `M1/AB` FAILs.
- M2 starts if the aggregate `D/M1` is at most 0.97 with its upper bound, no cell of it FAILs, and the placements agree: the estimate of `D/M1` is under 1 in every cell of the placements. A lower bound over 0.97 ends #518 without a new hasher. Else UNRESOLVED, for the owner.
- Peak RSS: at most max(1 MiB, 5%) over `A`.

**Cells.** The families and weights of M0 (17 cells, K/WORK 1/0) give the aggregate, unchanged. Beside it:
- `rc-hybrid`, mandatory: `op_ref_update`, `adaptive_churn` (both in the aggregate already), and also `adaptive_churn_noalloc`, `http_cycle_dynamic`, `http_cycle_lexical`, `dynamic_vec_phased`, `repeat_decrement_phased`, `adaptive_fanout`, `op_ref_pop`, `op_ref_pregate`. A second aggregate, over the same ten families under `rc-hybrid` alone.
- `Full`: `op_ref_update` tracing and the 5,404 `Full`s of `dynamic_vec_phased` tracing.
- Other K/WORK as in M0: `adaptive_churn` and `http_cycle_dynamic` rc at 256/64 and 4096/16384.
- `arena_baseline` stays UNRESOLVED until #503 and is not measured again: every step has measured it.

**Method.** 30 rounds of fresh copies, paired, for all cells. 21 placements x 3 runs, unpaired, for the cells that need a verdict independent of copies: `op_ref_update` off, rc, rc-hybrid; `op_ref_pop` rc; `adaptive_churn` rc, rc-hybrid; `adaptive_churn_noalloc` rc, rc-hybrid; `http_cycle_dynamic` rc, rc-hybrid; `http_cycle_lexical` rc; `dynamic_vec_phased` rc; `adaptive_fanout` rc-hybrid; the `Full`s.
`adaptive_fanout` rc: 42 placements x 5 runs. Its noise in the three campaigns so far is 4-7% per run, so 21 x 3 would give about +-2.4% and probably no verdict; this gives about +-1.4%. Only the archives of the comparisons, all in one call.
Both verdicts of a cell are reported. **`adaptive_fanout` is decided by its placements**: that is the measurement it lacked.

**Profile.** Share of `hash_one` and of map functions that are not inlined, `perf record`, `A` against `M1`, three runs each.

**Budget** 30 minutes for the timed part. A cell without its line of completion in the log is NOT_RUN and its rows are dropped. Nothing is extended after a result is seen. The full campaign is #503.
