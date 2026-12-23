# #517 M3: BOLT once, against the PGO archive. Written before measuring

- Variants, all linked by LLD from the same objects: **P** (PGO archive), **P+q** (the same with relocations kept, the input of BOLT), **P+bolt**. BOLT profile from the training programs only.
- 30 fresh copies of one executable per variant, 3 runs each, cells `op_ref_update` rc and tracing, `adaptive_churn` rc, `adaptive_churn_noalloc` rc. The unit is the file.
- KEEP for further work only if P+bolt is at least 3% faster than P+q in the geometric mean of the four cells, or if its share of slow files (over 5% above the median) is lower with intervals that do not overlap.
  Otherwise REJECT. No production code in either case.
