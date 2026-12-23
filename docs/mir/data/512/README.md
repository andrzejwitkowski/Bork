# #512: the owner hint, measurements of the production code

**Decision: KEEP**, once CI is green on the pull request. Summary: `docs/mir/adaptive-benchmark.md`. Contract and proof: RFC 0008 §9.7. The study that chose this variant
(census, prototype, variants A-D, exact potential) is in `m0/`; its numbers are of a throwaway prototype.

Base 8cb71ea (after #511). Candidate runtime 9c94444; later commits change tests, the harness and documents only. Compiler of 501-m9d on both sides (`src/` unchanged since).
AMD Ryzen AI 9 HX 470, 24 CPUs, shared desktop, not isolated, rustc 1.97.1, small allocator. One process at a time, pinned to CPU 2. `campaign.sh` runs in a scope with `MemoryMax=4G` and
refuses to start below 6 GiB available (when these rows were taken it looked once, at the start; now it looks before every cell and stops with BLOCKED); the repeats and `perf stat` were pinned but ran outside that scope. No process ran out of memory.

- `scale.md`: all phases, sizes, policies and both orders. `scale.jsonl.gz`: `campaign.sh scale`, the two `dynamic_vec_*phased` templates. Candidate: median of 3 runs; base: 1 run, limit 20 s.
- `ab.jsonl.gz`: 21 alternating pairs per cell, against 8cb71ea, 8d58c39 (after #509) and db89c2b (before #509), and the candidate against itself (`aa`).
- `ab-repeat.jsonl.gz`, `perf-stat.txt`: cells near or over the gate again; user-mode instructions and cycles, 9 runs.
- `ab-before-lookup-fix.jsonl.gz`: the first implementation (b4bb128), which failed the gate on `adaptive_churn`/rc.
- `programs-n3000.txt.gz`: the 19 programs of `m0/programs` with the production runtime; same output and arenas destroyed as the prototype in all 76 cells. Ten cells at 256/64 need 1-2
  analyses fewer, because the scan now starts from the target of the hint.
- `hint-costs.txt`: the time of one check, by outcome.
- `mutations.txt`: 19 mutations of the final code and what caught them.
- `MANIFEST.txt`: checksums. The host name and home directory in the rows are replaced by `host` and `~`.

Tests of the final code: runtime library 377/377 (with the `Full` oracle); under `debug-runtime` the hint, propagation, pruning, certificate, container, epoch, trigger and policy suites and the four
integration tests; `trigger_safepoint` 7/7 and `adaptive_publication` 95/95 with LLVM; the harness self-test. The whole matrix, calibration and accept: NOT_RUN, left to #503.

The random container test (150 seeds, 120 steps, each policy, each with and without the hint) compares live arenas, pending flag, settled generations and arenas collected after every step. It used the hint 1723 (rc) and
1512 (rc-hybrid) times, and every kind of miss at least 49 times.

Limits. A link changed between old elements still costs an analysis of the graph. An owner with more than 32 newer registry entries, a slot moved by growth and an enum payload are misses. With several unlinked elements in one
batch (256/64) only one is proven. `Vec` of enums with references does not exist in the language; an enum object was tested instead.

A failed check costs one unit in `adaptive_churn` (the owner has no root). The dearest miss, 33 units, does not occur in any workload; alone it takes about 30 ns more than no check, and it drops the hint, so it needs a new store
to happen again.

## Tests that changed

"Decoy" is a real store between two rooted arenas before the last roots go, so the hint names that edge and the test is again about what it was written for. No switch turns the hint off in these tests. Their assertions are unchanged, except in the
last row.

| test | property | why the result changed | how it is still checked |
|---|---|---|---|
| propagate: a_path_through_an_arena_outside_the_batch_proves_nothing | the scan does not leave the batch | the hint names the owner outside it | decoy |
| propagate: a_buffer_is_read_only_if_the_budget_covers_all_of_it | a buffer dearer than the budget is not scanned | the hint reads one slot of it | decoy |
| propagate: a_candidate_that_died_is_neither_proven_nor_in_the_way | a dead candidate does not disturb the scan | the hint proved the one the scan should | decoy |
| propagate: a_scan_cut_short_keeps_what_it_proved, every_entry_looked_at_is_paid, many_wide_candidates_share_one_budget, the_largest_batch_below_the_soft_cap | exact units of the scan | the hint took units from the shared budget, or left nothing to scan | decoy |
| propagate: garbage_next_to_a_proven_chain_does_not_wait | the scan proves three of the batch | the hint proved one of them | decoy |
| propagate: certificates_go_first_and_come_only_from_an_analysis; prune: certificates_come_only_from_an_analysis; memo: an_empty_batch_may_certify_and_be_settled | a certificate comes from an analysis only | the generation to be analysed was pruned | decoy |
| propagate: a_full_that_is_due_is_not_replaced; prune: hybrid_accounts_only_for_analyses_that_ran | a due `Full` runs; only analyses are charged | the analyses that make it due were pruned | decoy, so the R-hybrid `Full` is reached |
| prune: pruning_has_its_own_clock | time of pruning apart from analysis | the second generation was pruned | decoy |
| trigger_safepoint: a_list_built_through_one_variable_needs_no_analysis_per_node | a program's nodes are proven by the scan | with one candidate per step the hint proves it | **the program and two assertions changed**: two lists are built at once; hint and scan together prove n - 4 nodes, and the scan alone at least n/2 - 4 (before: the scan all n - 4; with N=200, 96 instead of 196) |

`an_enum_is_never_traced` and `without_a_root_in_the_batch_nothing_is_scanned`, which failed with the prototype, needed no change: the units of the hint are counted apart. Pruning by the hint itself is tested in `hint_tests.rs`.
