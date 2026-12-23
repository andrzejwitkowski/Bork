# #517 M4: does an unrelated change of the runtime change the speed? Written before measuring

**Changes**, each on its own, applied to a copy of the runtime at ac843e5 (`m4.py`): `cold` a function that never runs grows by some kilobytes; `newfn` six new functions in the collector; `order` other order of the modules and the interface functions;
`analyze` the analysis gets a large branch that is never taken. `none` is the unchanged runtime. Rebuilding it gives the same bytes (M0), so it is no case of its own. `prev` = de6f979 to ac843e5, reported apart because it changes the algorithm.

**Archives.** `A-x` ordinary; `P-x` PGO with a profile trained on x itself; `S-x` PGO with the profile of the repository, which is stale for x (`EXPERIMENTAL_STALE`, only here: the product refuses it).
It is checked that the added code is in the linked program and that hot functions have moved.

**Measure.** 6 cells, standard link (GNU ld), 10 fresh copies per archive, 3 runs each. The value of an archive is the median of its copies, so that one slow file does not count as an effect of the change; the share of slow files is reported beside it.
**Resilience** of A and of P in a cell: (max - min) / median of the values over `none`, `cold`, `newfn`, `order`, `analyze`; and the worst change.
PGO *improves resilience* only if its figure is at most half of that of A in the sensitive cells, `op_ref_update` and `adaptive_churn`. *Stale* profile: loss = S-x / P-x.
`align` acts on the program, whose code does not change here: `arena_baseline` with and without it on every A-x.
