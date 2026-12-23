## 30 copies of one standard link

| cell | archive | median ms | p95 / median | max / median | slow files | noise in one file | L1I misses M, median, slowest file |
|---|---|---|---|---|---|---|---|
| upd/rc | P | 114.4 | 1.050 | 1.195 | 1 of 30 | 0.5% | 4.68, 29.13 |
| upd/rc | P+q | 114.5 | 1.075 | 1.179 | 2 of 30 | 0.8% | 4.73, 26.80 |
| upd/rc | P+bolt | 116.3 | 1.005 | 1.238 | 1 of 30 | 0.5% | 0.84, 29.90 |
| upd/tracing | P+bolt | 119.7 | 1.004 | 1.005 | 0 of 30 | 1.2% | 4.44, 4.37 |
| upd/tracing | P+q | 119.9 | 1.145 | 1.426 | 3 of 30 | 0.6% | 5.57, 57.24 |
| upd/tracing | P | 119.9 | 1.006 | 1.027 | 0 of 30 | 0.5% | 5.54, 12.78 |
| churn/rc | P+bolt | 112.7 | 1.009 | 1.275 | 1 of 30 | 0.4% | 6.93, 40.04 |
| churn/rc | P | 112.1 | 1.109 | 1.117 | 2 of 30 | 0.9% | 7.72, 22.28 |
| churn/rc | P+q | 112.2 | 1.236 | 1.299 | 5 of 30 | 0.6% | 7.74, 43.60 |
| noalloc/rc | P+q | 109.7 | 1.017 | 1.239 | 1 of 30 | 1.3% | 3.70, 30.39 |
| noalloc/rc | P+bolt | 112.1 | 1.017 | 1.020 | 0 of 30 | 1.2% | 2.32, 2.38 |
| noalloc/rc | P | 109.6 | 1.033 | 1.046 | 0 of 30 | 1.2% | 3.64, 9.22 |

P: 3 slow of 120, 2.5% (95% 0.9-7.1%)

P+q: 11 slow of 120, 9.2% (95% 5.2-15.7%)

P+bolt: 2 slow of 120, 1.7% (95% 0.5-5.9%)

## Against P+q

| cell | archive | mean / P+q, 95% over files | p95 / median of P+q | worst / median of P+q | files over 1.03 |
|---|---|---|---|---|---|
| upd/rc | P | 0.999 (0.982-1.018) | 1.048 | 1.193 | 3 of 30 |
| upd/rc | P+bolt | 1.014 (0.995-1.036) | 1.021 | 1.257 | 1 of 30 |
| upd/tracing | P+bolt | 0.976 (0.945-0.996) | 1.002 | 1.003 | 0 of 30 |
| upd/tracing | P | 0.980 (0.947-1.000) | 1.006 | 1.027 | 0 of 30 |
| churn/rc | P+bolt | 0.988 (0.958-1.016) | 1.013 | 1.281 | 1 of 30 |
| churn/rc | P | 0.982 (0.954-1.006) | 1.108 | 1.116 | 2 of 30 |
| noalloc/rc | P+bolt | 1.015 (0.998-1.026) | 1.040 | 1.042 | 5 of 30 |
| noalloc/rc | P | 0.994 (0.976-1.006) | 1.033 | 1.046 | 2 of 30 |

P: 7 of 120 files more than 3% slower than the median file of P+q: 5.8% (95% 2.9-11.6%)

P+bolt: 7 of 120 files more than 3% slower than the median file of P+q: 5.8% (95% 2.9-11.6%)

P / P+q, geometric mean of the four cells: 0.990 (0.980-1.000)  
P+bolt / P+q, geometric mean of the four cells: 0.999 (0.988-1.010)  
