# #518, final targeted qualification of M1

    M1 AS A WHOLE: KEEP. 0.786 (0.780-0.791) of the time of bb07167; every cell PASS, on copies and on placements
    M1c ALONE: no loss found. 0.970 (0.964-0.976) against M1a + M1b; all 15 cells of the placements PASS, no cell FAILs
    `adaptive_fanout` rc, owed by M1c: PASS, 0.999 (0.995-1.003) over 42 placements
    RC-HYBRID: PASS, 0.794 (0.787-0.800) of bb07167 over the ten families under this policy alone
    M2: START. A cheap hash gives the finished M1 another 0.758 (0.752-0.765); 3% were asked for
    STILL UNRESOLVED on copies, M1c against M1a + M1b: six cells, listed below. `arena_baseline`: UNRESOLVED (#503). PGO: NOT VALIDATED

Plan and gates: `GATES.md`, committed before the first run (`725fff0` in the pull request) and not changed since. All cells: `tables.md`. 25 minutes 45 seconds of the 30, nothing cut off. One shared Zen 5, one process at a time.

`A` is bb07167, `AB` has M1a and M1b, `M1` is the runtime of 91805a0, `D` is a throwaway build of `M1` with splitmix64 and a random seed per map in all maps keyed by `ArenaId`.

## Time

30 copies, and where measured the placements after the stroke.

| cell | the whole of M1, `M1/A` | M1c alone, `M1/AB` | what M2 could add, `D/M1` |
|---|---|---|---|
| `op_ref_update` off | 0.784 / 0.790 | 0.981 / 1.002 | 0.734 / 0.699 |
| rc | 0.806 / 0.788 | 1.014 (0.988-1.043) **UNRESOLVED** / 1.001 PASS | 0.736 / 0.698 |
| rc-hybrid | 0.793 / 0.788 | 0.981 / 1.003 | 0.733 / 0.698 |
| `op_ref_pregate` off, rc | 0.642, 0.637 | 0.965, 0.985 | 0.690, 0.708 |
| rc-hybrid | 0.638 | 1.006 (0.979-1.035) **UNRESOLVED** | 0.688 |
| `op_ref_pop` off | 0.819 | 0.998 | 0.717 |
| rc | 0.812 / 0.797 | 0.987 / 0.993 | 0.705 / 0.719 |
| rc-hybrid | 0.823 | 1.036 (1.002-1.069) **UNRESOLVED** | 0.705 |
| `adaptive_churn` off | 0.874 | 0.998 | 0.843 |
| rc | 0.839 / 0.835 | 0.993 / 0.999 | 0.772 / 0.751 |
| rc-hybrid | 0.825 / 0.831 | 1.002 / 0.998 | 0.743 / 0.748 |
| `adaptive_churn_noalloc` off | 0.791 | 0.995 | 0.743 |
| rc | 0.797 / 0.798 | 0.980 / 0.997 | 0.789 / 0.772 |
| rc-hybrid | 0.789 / 0.800 | 0.977 / 1.000 | 0.806 / 0.772 |
| `http_cycle_dynamic` rc | 0.736 / 0.756 | 0.858 / 0.873 | 0.762 / 0.760 |
| rc-hybrid | 0.790 / 0.801 | 0.869 / 0.883 | 0.737 / 0.736 |
| `http_cycle_lexical` rc | 0.825 / 0.829 | 0.995 / 1.000 | 0.752 / 0.760 |
| rc-hybrid | 0.833 | 1.003 | 0.747 |
| `dynamic_vec_phased` rc | 0.793 / 0.797 | 0.919 / 0.918 | 0.781 / 0.767 |
| rc-hybrid | 0.838 | 0.937 | 0.764 |
| `repeat_decrement_phased` rc | 0.826 | 1.013 (0.988-1.043) **UNRESOLVED** | 0.790 |
| rc-hybrid | 0.819 | 0.975 | 0.798 |
| `adaptive_fanout` rc | 0.808 / 0.823 | 0.981 / **0.999 (0.995-1.003) PASS** | 0.808 / 0.769 |
| rc-hybrid | 0.809 / 0.826 | 0.978 / 1.005 | 0.789 / 0.769 |
| `op_ref_update` tracing | 0.861 | 1.009 (0.979-1.039) **UNRESOLVED** | 0.780 |
| 5,404 `Full` (tracing) | 1.013 / 1.004 | 1.001 / 1.002 | 0.667 / 0.658 |
| `adaptive_churn` rc 256/64, 4096/16384 | 0.822, 0.827 | 1.001, 0.984 | 0.717, 0.711 |
| `http_cycle_dynamic` rc 256/64 | 0.769 | 0.812 | 0.784 |
| 4096/16384 | 0.766 | 1.033 (0.918-1.164) **UNRESOLVED** | 0.756 |
| **aggregate of M0, ten families** | **0.786 (0.780-0.791)** | **0.970 (0.964-0.976)** | **0.758 (0.752-0.765)** |
| **`rc-hybrid` alone, the same families** | **0.794 (0.787-0.800)** | **0.975 (0.966-0.983)** | **0.750 (0.743-0.758)** |

- **The gain of M1c is the gain of two families,** `http_cycle_dynamic` and `dynamic_vec_phased`, where S is large. Elsewhere it is level: 0.993 to 1.005 over the placements.
- **The six UNRESOLVED cells are all on copies, against `AB`,** and they stay UNRESOLVED. `op_ref_update` rc has a PASS on its placements. The other five were not placed: `op_ref_pregate` and `op_ref_pop` rc-hybrid, `repeat_decrement_phased` rc, `op_ref_update` tracing, `http_cycle_dynamic` at 4096/16384. All six execute the same instructions as `AB` within 0.6% and take 0.987 to 1.006 of the cycles, so a real loss is not likely, but that is an argument and not a verdict. Against bb07167 all six PASS, the worst at 0.900 with its upper bound.
- **The `Full`s** gain nothing from M1: 1.013 (1.005-1.023) on copies, 1.004 (1.001-1.009) on placements, both PASS. They are the only cell of M1 that is not faster. In M1c they were UNRESOLVED on copies; that verdict is of that run and stays with it.

## `rc-hybrid`

Every family was measured, but not every one tells something new. In six of them (`op_ref_update`, `op_ref_pregate`, `op_ref_pop`, `adaptive_churn_noalloc`, `repeat_decrement_phased`, `adaptive_fanout`) the hybrid executes the same number of instructions as `rc` within 0.1%: it does the same work there, and the cell is a repetition.
It does other work in four: `http_cycle_dynamic` (47% more instructions than `rc` and 752 pauses instead of 602), `dynamic_vec_phased` (3% more), `http_cycle_lexical` (2% more), `adaptive_churn` (2% fewer). Those are 0.790, 0.838, 0.833 and 0.825 of bb07167, all PASS.

## Where the time goes now

Share of user cycles, medians of three profiles. They have about 400 samples each, so a value is good to some points; the ranges are in `tables.md`.

| cell | SipHash (`hash_one`), before -> M1 | other map functions, not inlined |
|---|---|---|
| `op_ref_update` off | 21.5% -> 19.2% | 4.5% -> 4.2% |
| rc | 21.9% -> 19.9% | 7.8% -> 7.5% |
| rc-hybrid | 29.2% -> 26.2% | 4.8% -> 6.4% |
| `op_ref_pregate` off | 26.6% -> 21.4% | 3.2% -> 2.1% |
| `op_ref_pop` rc | 22.4% -> 14.7% | 7.0% -> 8.5% |
| `adaptive_churn` off | 17.4% -> 15.9% | 10.1% -> 12.2% |
| rc | 22.6% -> 17.3% | 10.4% -> 11.5% |
| rc-hybrid | 23.3% -> 18.4% | 7.3% -> 9.4% |
| `adaptive_churn_noalloc` rc | 19.9% -> 18.8% | 11.0% -> 13.1% |
| `http_cycle_dynamic` rc | 27.4% -> 20.4% | 12.9% -> 6.3% |
| `http_cycle_lexical` rc | 23.4% -> 20.0% | 8.3% -> 12.1% |
| `dynamic_vec_phased` rc | 30.8% -> 21.8% | 13.1% -> 8.8% |
| `repeat_decrement_phased` rc | 19.7% -> 16.6% | 8.7% -> 12.7% |
| `adaptive_fanout` rc | 20.8% -> 15.9% | 7.9% -> 10.4% |

The lookups that remain still spend 15-26% of the program in SipHash. That is why M2 has more to give than its 3%.

## Memory and pauses

Peak RSS of M1 against bb07167, eight cells: between -800 and +64 KB. PASS (limit 1 MiB or 5%). p50 of a pause: `http_cycle_dynamic` rc 208 -> 154 us, rc-hybrid 174 -> 150, `dynamic_vec_phased` 213 -> 163. The longest pauses do not change, 0.64 ms and 0.65.

## Decision about M2

Gate: aggregate `D/M1` at most 0.97 with its upper bound, no FAIL, every placement under 1. Found: 0.758 (0.752-0.765), all 31 cells PASS on copies and all 15 on placements, the placements between 0.658 and 0.772. **M2 starts.**

`D` is an indication and not a forecast: it changes all maps at once and is not the code that will be written. The transformed source without the cheap hash (`Dplain`) differs from `M1` in three functions, so the gain is the gain of the hash. Which maps deserve it is decided map by map in M2.

## Not measured

`arena_baseline` again (UNRESOLVED in every step so far), `pgo` archives (**PGO NOT VALIDATED**), the `paged` allocator, another processor, other K/WORK than two for `rc` and none for `rc-hybrid`. The full campaign is #503.
