# #512: the owner hint, measurements of the production code

**Decision: KEEP**, once CI is green on the pull request. Summary: `docs/mir/adaptive-benchmark.md`. Contract and proof: RFC 0008 §9.7. The study that chose this variant
(census, prototype, variants A-D, exact potential) is in `m0/`; its numbers are of a throwaway prototype.

Base 8cb71ea (after #511). Candidate runtime 9c94444; later commits change tests, the harness and documents only. Compiler of 501-m9d on both sides (`src/` unchanged since).
AMD Ryzen AI 9 HX 470, 24 CPUs, shared desktop, not isolated, rustc 1.97.1, small allocator. One process at a time, pinned to CPU 2, in a scope with `MemoryMax=4G`; the
campaign refuses to start below 6 GiB available. No process ran out of memory.

- `scale.jsonl.gz`: `campaign.sh scale`, the two `dynamic_vec_*phased` templates. Candidate: median of 3 runs; base: 1 run, limit 20 s.
- `ab.jsonl.gz`: 21 alternating pairs per cell, against 8cb71ea, 8d58c39 (after #509) and db89c2b (before #509), and the candidate against itself (`aa`).
- `ab-repeat.jsonl.gz`, `perf-stat.txt`: cells near or over the gate again; user-mode instructions and cycles, 9 runs.
- `ab-before-lookup-fix.jsonl.gz`: the first implementation (b4bb128), which failed the gate on `adaptive_churn`/rc.
- `programs-n3000.txt.gz`: the 19 programs of `m0/programs` with the production runtime; same output and arenas destroyed as the prototype in all 76 cells. Ten cells at 256/64 need 1-2
  analyses fewer, because the scan now starts from the target of the hint.
- `mutations.txt`: 19 mutations of the final code and what caught them.
- `MANIFEST.txt`: checksums. The host name and home directory in the rows are replaced by `host` and `~`.

Tests of the final code: runtime library 377/377 (with the `Full` oracle); under `debug-runtime` the hint, propagation, pruning, certificate, container, epoch, trigger and policy suites and the four
integration tests; `trigger_safepoint` 7/7 and `adaptive_publication` 95/95 with LLVM; the harness self-test. The whole matrix, calibration and accept: NOT_RUN, left to #503.

The random container test (150 seeds, 120 steps, each policy, each with and without the hint) compares live arenas, pending flag, settled generations and arenas collected after every step. It used the hint 1723 (rc) and
1512 (rc-hybrid) times, and every kind of miss at least 49 times.

Limits. A link changed between old elements still costs an analysis of the graph. An owner with more than 32 newer registry entries, a slot moved by growth and an enum payload are misses. With several unlinked elements in one
batch (256/64) only one is proven. `Vec` of enums with references does not exist in the language; an enum object was tested instead.
