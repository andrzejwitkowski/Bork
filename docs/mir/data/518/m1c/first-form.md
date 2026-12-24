# The first form of M1c, rejected

It also reserved the *list* of D and made it exact afterwards (`ids.shrink_to_fit()`). Its raw rows were overwritten by the next run; these are the tables as they were printed. Against the parent.

| cell | 30 copies | 21 placements | instructions |
|---|---|---|---|
| `http_cycle_dynamic` rc | 0.870 (0.845-0.891) PASS | 0.874 (0.871-0.878) PASS | 0.824 |
| `dynamic_vec_phased` rc | 0.902 (0.874-0.922) PASS | 0.919 (0.916-0.922) PASS | 0.850 |
| `adaptive_fanout` rc | 1.023 (0.988-1.062) UNRESOLVED | - | 0.995 |
| `op_ref_update` off | 1.001 (0.974-1.024) PASS | - | 1.004 |
| `op_ref_update` rc | 1.059 (1.045-1.075) **FAIL** | 1.031 (1.018-1.049) UNRESOLVED | 1.005 |
| `adaptive_churn` rc | 1.075 (1.042-1.110) **FAIL** | 1.061 (1.050-1.072) **FAIL** | 1.011 |
| `adaptive_churn_noalloc` rc | 1.024 (1.004-1.047) UNRESOLVED | - | 1.008 |
| `http_cycle_lexical` rc | 1.063 (1.040-1.085) **FAIL** | - | 1.009 |
| 5,404 `Full` (tracing) | 0.992 (0.966-1.018) PASS | 1.010 (1.008-1.012) PASS | 1.003 |

## Which part

A quick look over 10 placements x 2 runs, medians, no intervals: enough to find the cause, not a qualification.

| variant | `adaptive_churn` rc | `op_ref_update` rc | `http_cycle_lexical` rc |
|---|---|---|---|
| G of the first form alone | 1.057 | 1.028 | 1.045 |
| E alone | 0.998 | 0.995 | 1.001 |
| R alone | 1.001 | 1.010 | 0.997 |
| only the table reserved | 1.005 | 1.000 | - |
| the table reserved and shrunk (the form that stayed) | 1.007 | 0.999 | - |
| nothing reserved, only the list made exact | **1.057** | 1.016 | - |

The functions `analyze`, `prove`, `take_work` and `collect` are larger in the archives with that call, though none of them contains it.
