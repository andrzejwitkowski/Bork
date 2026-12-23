| cell | variant | layouts | time / base, 95% | 3% gate | cycles | instructions | spread | max/min-1 | noise in one file | L1I misses M |
|---|---|---|---|---|---|---|---|---|---|---|
| loops4/off | A | 12 | 1.000 (1.000-1.000) | - | 1.000 | 1.000 | 0.7% | 1.1% | 1.4% | 2.75 |
| loops4/off | A:align | 12 | 1.004 (1.002-1.006) | PASS | 1.004 | 1.000 | 0.9% | 1.1% | 2.0% | 2.77 |
| loops16/off | A | 12 | 1.000 (1.000-1.000) | - | 1.000 | 1.000 | 1.7% | 3.6% | 1.3% | 2.39 |
| loops16/off | A:align | 12 | 0.990 (0.983-0.995) | PASS | 0.989 | 1.000 | 0.7% | 1.1% | 2.1% | 2.57 |
| loops64/off | A:align | 12 | 1.002 (1.000-1.005) | PASS | 1.002 | 1.000 | 0.6% | 1.0% | 1.1% | 0.63 |
| loops64/off | A | 12 | 1.000 (1.000-1.000) | - | 1.000 | 1.000 | 0.9% | 1.0% | 1.3% | 0.66 |

aggregate (GATES.md), geometric mean of time: {'A': 1.0, 'A:align': 0.9987}
