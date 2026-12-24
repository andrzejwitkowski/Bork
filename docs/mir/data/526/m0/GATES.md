# #526: gates, written before the first timed run of M0

Decided by the owner on 2026-12-24 (D3). They hold for the production change, M1a. M0 measures the same way, but its programs are made by editing LLVM IR, so its result is an estimate and decides only CONTINUE / REWORK / REJECT.

**What is compared:** two compilers. The objects of the programs differ. **The archive of the runtime is one and the same file**, that of cd74967 (`8d3125519ec181f4`), layout `none`.

- `T` today. `Ra` without the rehomes that meet all premises of M1a. `Rb` as `Ra`, and also those with only allocations and plain values in between (M1b).
- All three from the IR that `bork build` dumps, through one `opt` and one `llc`. `T` has the same machine code as `bork build`.

**KEEP (M1a, later)** if no cell FAILs, and
- A: the upper bound (95%) of the aggregate is at most 0.97; or
- B: at least two of the ten families have an upper bound of at most 0.97, and the upper bound of the aggregate is at most 1.00.

Per cell as before: upper bound <= 1.03 PASS, lower bound > 1.03 FAIL, else UNRESOLVED, which stays UNRESOLVED and is named. Ten families, weights and method of `../../518/m0/GATES.md`: 30 rounds of fresh copies, paired; 21 placements x 3 runs, unpaired.

**M0**
- CONTINUE if the proof holds for M1a and the estimate meets A or B with no FAIL. REWORK if a premise has to change or the estimate is UNRESOLVED. REJECT if the proof fails, or the estimate misses both A and B.
- **M1b** is worth a proof only if `Rb/Ra` has an upper bound of at most 0.97 in at least one family. Otherwise it is dropped.

**Cells.** The 17 of the aggregate, on copies. `op_ref_pop` has no such rehome, its three objects are equal: it shows the noise. Placements for all of them but `op_ref_pop`.
Also reported: calls, classifications and lookups removed, instructions, cycles, peak RSS.

**Budget** 15 minutes. What is not reached is NOT_RUN. Nothing is extended after a result is seen.
