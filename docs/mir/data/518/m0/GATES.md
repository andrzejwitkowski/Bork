# #518 M0: definitions and gates, written before the first measurement of time

Base: bb07167. Archive under test: the one `build.rs` compiles and `bork build` links (`bccfb89c…`, rebuilt by hand to the same bytes), layout `none`. `bork` is the binary of the same tree built for #517.
**Seen before this was written:** the operation counts (`counts.md`), the collision counts of the hash candidates (`hash-dist.md`) and the results of the runtime's tests. They chose the cells of the single steps, the form of M1c and which hashers are out. No time had been measured.

**Variants**, one throwaway patch with switches (`variants.patch`, `amap.rs`), never in the tree:
- `A` today's archive, unpatched source.
- `B1` = M1a, `create_in` in one borrow and two lookups. `B2` = M1b, membership in D read from the control. `B3` = M1c, the map of S grows fourfold. `B` = all three.
- `C` = A with the cheap hash, `D` = B with the cheap hash. Seeded at random once per thread (so per domain).
- `X` = two further savings the counts showed, not part of the plan: one hash for "look up, then insert" in S and in the candidates; no D under `off`. `BX`, `DX` = B, D with them.
- The hasher of C and D is the fastest candidate in `hashq time` whose collisions pass: over all key sets the mean of groups per hit and per miss at most 1.05 times that of SipHash, the worst seed at most 1.25 times its worst seed.

**Names.** `adaptive_phased` of the plan does not exist; `repeat_decrement_phased` stands for it. "Request with a dynamic cache" is `http_cycle_dynamic` and counts once. `op_ref_update` opens the gate before its loop, so `op_ref_pregate` (forward edges only) covers "op_ref_update pre-gate".

**Cells** (program/policy, K/WORK 1/0) and families; the aggregate gives every family the same weight, and the cells of a family share it (geometric mean of time ratios):

| family | cells |
|---|---|
| update | `upd/off`, `upd/rc`, `upd/rc-hybrid` |
| pre-gate | `pre/off`, `pre/rc` |
| pop | `pop/off`, `pop/rc` |
| churn | `churn/off`, `churn/rc`, `churn/rc-hybrid` |
| noalloc | `noalloc/off`, `noalloc/rc` |
| dynamic cache | `hcycle/rc` |
| lexical cache | `hlex/rc` |
| dynamic Vec | `vec/rc` |
| phased | `phased/rc` |
| fanout | `fanout/rc` |

Outside the aggregate: `upd/tracing` (control), `arena/rc` (guard), and other K/WORK: `churn/rc`, `hcycle/rc`, `vec/rc` at 256/64, `churn/rc`, `hcycle/rc` at 4096/16384.
Single steps only where the counts show work saved: B1 in `upd/off`, `upd/rc`, `pre/off`, `pop/rc`, `churn/rc`, `noalloc/rc`, `hlex/rc`; B2 in `upd/rc`, `churn/rc`, `noalloc/rc`, `hlex/rc`, `hcycle/rc`, `vec/rc`; B3 in `hcycle/rc`, `vec/rc`; BX and DX in `upd/rc`, `churn/off`, `churn/rc`, `hcycle/rc`, `vec/rc`.

**Measure.** As #517 M0: wall time, CPU 2, one process at a time, sibling thread watched, at least 3 GiB free. Counters: user cycles, instructions, L1D misses, cache misses, branch misses, in one group that runs 100% of the time.
A *round* takes a fresh copy of the executable of every variant, runs each once unmeasured and once measured, in an order that rotates a random permutation. 30 rounds. The pair is the round; interval: 95% bootstrap over the rounds of the mean log ratio.
All copies of a variant share one link, so that interval **does not contain the effect of code placement**. Therefore also: 21 random orders of the runtime's functions (LLD) x 3 runs for A, B, C, D in `upd/off`, `upd/rc`, `pop/rc`, `churn/rc`, `noalloc/rc`, `hcycle/rc`, unpaired; and `arena/rc` over 12 program offsets with A, B, D.

**Verdicts.** Regression gate per cell against A: upper bound <= 1.03 PASS, lower bound > 1.03 FAIL, else UNRESOLVED.
- M1 is worth building if the aggregate B/A is at most 0.97 with its upper bound, and no cell FAILs. A single step may stay without 3% if it removes work and no cell FAILs.
- M2 has potential if the aggregate **D/B** is at most 0.97 with its upper bound, no cell of D/B FAILs, and the random orders agree in direction. Lower bound over 0.97: no potential. Else UNRESOLVED. C/A decides nothing.
- Gate opening: 1,000 to 1,000,000 arenas, 5 processes each. Superlinear if from 10,000 to 1,000,000 the cost per arena grows by more than 1.5 times that of A.
- Peak RSS: at most max(1 MiB, 5%) over A.

**Budget** 30 minutes of measuring. What does not fit is NOT_RUN. Not extended after a result is seen.

**Changed after the hash and gate measurements and before any program was timed:** the rule above picked `split` (splitmix64 finalizer). `fold` was up to 1.3 ns faster per lookup but has bad seeds. A seed shared by the maps of a domain failed the gate rule, so C and D seed every map apart, as the standard maps do. Gate opening was also measured at 60% of a power of two, where the model expects the worst; equal powers of ten had hidden it.
