# #502 M1: truncated closure, evidence for the proof

The proof is in RFC 0008 §9.7 (Lemmas F1, F2, Theorem F, Corollaries F3-F5). Nothing here is production code; the patches are throwaway. Base de6f979, compiler and host as in `../m0/MANIFEST.txt`.
Shared desktop: instruction counts are exact, cycles and times indicative. Nothing here is accepted production performance.

**Decisions of the owner after M0:** A continues. B0 is rejected. B1 becomes a research issue of its own, deferred until after #503 and #395; it blocks neither #502 nor M9.

## 1. The model (`model.py`, `model.txt`)

Random multigraphs of up to 8 arenas, any candidates that satisfy CI, any set of live arenas as the cut. 630,818 cases, 266,408 with less work, 394,516 with garbage, 357,302 with a seed in the cut set: the same garbage in the same order as the full closure. What happens
without a premise:

| broken | result |
|---|---|
| cut at a dead arena (a wrong bound) | leaks, never destroys a live arena (F1) |
| leases of owners that were not visited are subtracted | **destroys live arenas** |
| a seed lost (CI) | leaks |
| the lease onto a live seed not recorded; a live seed dropped as well | never wrong, as Theorem F and Lemma P say |

It checks the argument, not the runtime.

## 2. The 5% of M0 (`perf.txt`, `perf.sh`)

Cause confirmed: variant A looked each new target up in the table of arenas to test it, and the analysis looked it up again to visit it. `a` is that version, `a1` keeps what the test found, `a2` also drops the lookup in the index of D.

| whole program, ratio to the base | instructions a / a1 / a2 | cycles a / a1 / a2 |
|---|---|---|
| `http_read_dynamic`, rc 1/0 (never cuts) | 1.100 / 1.034 / 0.942 | 1.047 / 0.921 / 0.812 |
| `http_link_dynamic`, rc 1/0 (never cuts) | 1.101 / 1.034 / 0.942 | 1.044 / 0.912 / 0.809 |
| `http_write_dynamic`, a write in every request, rc 256/64 | 1.090 / 1.030 / 0.947 | 1.031 / 0.918 / 0.824 |
| `http_cycle_lexical`, rc 1/0 | 0.050 in all | 0.046-0.047 |
| `op_ref_update`, rc 1/0 (one analysis) | 1.0000 in all | 1.034 / 1.020 / 1.014 |
| `adaptive_churn`, rc 1/0 | 1.000 / 1.002 / 1.002 | 1.008 / 1.006 / 1.013 |

- `a1` executes 3% more instructions than the base and still needs 8% fewer cycles. Part of that is no merit of the truncation: looking an arena up when it is found, not when it is visited, would help the base too.
- `tracing`, whose every analysis is a `Full` and never cuts, also runs through the moved lookup: `a1` has 0.892 and 0.848 of the base's cycles (`http_read_dynamic`, `http_cycle_lexical`; raw rounds in `perf-tracing-raw.txt`).
- `perf.txt` holds medians of 5-11 interleaved rounds; its single rounds were not kept. `perf.sh` saves them now.
- `op_ref_update` runs the same instructions to 0.002%, so its 1-3% of cycles are placement or noise. 7 rounds cannot tell; the 21 pairs of M2 have to.
- `a2` is faster still, but it replaces the index of D, the authority on membership, by the state of the arena. It is not needed for the gate and is not proposed.

## 3. What the global certificate is worth (`certificate.txt.gz`)

Truncated analyses with and without the certificate they may take by Corollary F5. Whole programs, W as in `../m0/GATES.md`; the arenas destroyed at every poll are the same in all three columns.

| program | policy, K/WORK | hits: base / A / A without | analyses | W |
|---|---|---|---|---|
| `http_read_only` | rc 1/0 | 3000 / 3000 / 0 | 2 / 2 / 1001 | 74,994 / 77,993 / 24,053,999 |
| | rc 256/64 | 62 / 62 / 0 | 2 / 2 / 64 | 53,720 / 56,719 / 1,544,601 |
| | rc-hybrid 1/0 | 3000 / 3000 / 0 | 2 / 2 / 1501 | 74,994 / 77,993 / 40,154,499 |
| `http_cycle_dynamic` | rc 1/0 | 1000 / 1000 / 0 | 2002 / 2002 / 2002 | 42.1 M / 24.1 M / 24.1 M |
| `http_chain_cut` | rc-hybrid 1/0 | 5495 / 5492 / 0 | 7503 / 7003 / 7482 | 163.9 M / 123.2 M / 130.9 M |
| `dynamic_vec_phased`, 100 changes | rc-hybrid 1/0 | 200 / 200 / 0 | 202 / 202 / 302 | 5.0 M / 5.2 M / 7.8 M |
| `http_cycle_lexical` | rc-hybrid 1/0 | 999 / 1 / 0 | 2001 / 1002 / 1002 | 42.1 M / 0.09 M / 0.09 M |

Under rc the hits of A equal those of the base everywhere, as F4 predicts. Under rc-hybrid they differ, because fewer sampled `Full`s run; `http_root_cycle` runs 11,504 analyses instead of 11,006 there, with 18% less work. Without the proof the certificate would have to be given up after a truncated analysis,
and a program that only reads its cache would do 310-510 times the work at 1/0 and 27-30 times at 256/64.

## 4. Existing tests against `a1` (`unit-tests.txt`)

375 of 377 runtime unit tests pass, the `Full` oracle included. The other two count visited arenas outside a tracked poll (`rc_hybrid_budget_start_strict_threshold_and_reset`: ordinary poll; `set_identity_ignores_order_and_only_exists_with_timing`: a direct call). `a1` truncates every `Incremental`; the RFC allows
only those of a tracked poll, so both should pass unchanged in M2. That is an expectation, not a result.

## 5. NOT_RUN

`debug-runtime` with `a1`; the 21-pair A/B; `tracing` and `Off`; N=100,000 and a million arenas (BLOCKED in M0 by the 6 GiB limit). All belong to M2 or later.
