# #517 M2: definitions and gates, written before measuring the product archive

Same programs, tools, CPU and rejection rules as `../m0/GATES.md`. **A** = the ordinary archive of `build.rs`, **P** = its PGO archive, made with the stored profile
`8970428fbf81bcbd04f0503156da5788ddd85243dda842e8051c5f7a30604595`. The profile is not changed during the campaign.
The two questions are judged apart; a failure of the second does not decide the first.

**1. Performance.** 21 function orders x 5 runs, 21 cells, time P / A, 95% over orders. Gate: aggregate of the runtime cells at most 0.97, and no runtime cell with a lower bound over 1.03. A cell with an upper bound over 1.03 is UNRESOLVED.

**2. Stability.** The unit is a *file*: 30 fresh copies of one standard link (GNU ld), 3 runs each, A and P, 8 runtime cells. Reported per cell, times relative to the median of the files of that archive:
median, p95, maximum, share of *slow files* (more than 5% over the median) with a 95% Wilson interval, and the noise between runs of one file. RESOLVED only if the share of slow files of P is not above that of A; otherwise UNRESOLVED.

**3. The 9 slow cases of M0** (D, more than 5% over the median of their cell). The original file again, 6 fresh copies, and the original after its pages were dropped from the page cache (6 times): same file, same bytes, other physical pages.
If dropping the pages changes the speed of the same file, the cause lies in where the pages are and not in the file; which mechanism of the processor it is stays open.

**4. Composition.** `none`, `align`, `pgo`, `align,pgo`: 12 program offsets x 5 runs, 10 cells. `align,pgo` is acceptable if it passes the 3% gate against `none`, and is preferred to `pgo` alone only if no cell is confirmed slower than `pgo` by more than 3%.

**5. Memory.** Gate of the owner: peak RSS grows by at most max(1 MiB, 5% of A). Measured over the number of arenas (1,000 to 300,000) and of threads, each with a domain of its own (1 to 64). A cost that grows with either is reported even if it is under the gate.

**6. Cost.** Time of a clean build of `bork`, archives on disk, `.text`, pauses.
Budget: 45 minutes of measuring.
