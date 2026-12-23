# #517 M4: resilience to later changes of the runtime

    `align`: RESILIENT. `arena_baseline` moves by 16.6% between the changed runtimes without it, by 0.1% with it
    ORDINARY ARCHIVE: moves by 0.5-1.5% in the runtime cells. No confirmed sensitivity left to remove
    PGO: does NOT improve resilience (0.9-3.5%) and keeps its tail of slow files. As an optimisation of speed it holds: 0.81-0.92 after every change
    STALE PROFILE: no loss measured after small changes. The product still refuses it
    #516: PASS on the archive users get (0.996-1.000)

One shared Zen 5. Gates and definitions: `GATES.md`; all numbers: `results.md`, `builds.txt`, `pr516.md`.

## 1. Unrelated changes

Four changes that do not touch the work of the hot code (a bigger cold function, new functions, another order, a bigger analysis). 10 copies per archive; the value is the median copy.

| cell | A, spread | P, spread | worst change, A | worst change, P |
|---|---|---|---|---|
| `op_ref_update` off | 0.6% | 1.1% | 1.005 | 1.000 |
| `op_ref_update` rc | 1.5% | 3.5% | 1.012 | 1.035 |
| `adaptive_churn` rc | 0.8% | 1.5% | 1.008 | 1.004 |
| `adaptive_churn_noalloc` rc | 0.5% | 2.1% | 1.005 | 1.010 |
| `repeat_decrement_phased` rc | 1.0% | 0.9% | 1.010 | 1.000 |
| `adaptive_scc` rc | 0.5% | 1.4% | 1.005 | 1.008 |

- **Judged by the median of copies, the ordinary runtime hardly reacts to its unrelated parts.** Part of the earlier trouble came from judging one file, or from the other archive (`cargo build --release`).
- The gate for PGO, half the spread of A, is missed. It does not make things worse in a way that matters for the mean: P stays 8-19% ahead after every change.
- Slow copies: A 1 of 360 (0.0-1.6%), P 19 of 360 (3.4-8.1%). The intervals do not overlap: **the PGO archive really is more prone to slow files.** The slowest was 1.31 times the median of A.
- `arena_baseline` runs none of the changed code, yet the change `cold` made it 15.7% slower, because its own loop moved. With `align` all six runtimes give 0.967-0.968.

## 2. Stale profile (harness only, `EXPERIMENTAL_STALE`)

- S / P is 0.973-1.014 over five changes and six cells, `prev` (the algorithm before #516) included. No loss that this measurement can show.
- rustc warned about 3-4 functions after `cold`, `analyze` and `prev`, and not at all after `newfn` and `order`. So the compiler does not reliably notice a stale profile; the hash in the manifest does.
- Useful limit seen here: changes of up to three functions. How a profile ages over many changes was not measured. If retraining becomes a burden, this is the evidence for a softer rule; none is proposed now.

## 3. #516 again

ac843e5 against de6f979, same build on both sides, 30 copies:

| cell | ordinary archive | PGO archive |
|---|---|---|
| `op_ref_update` rc | 1.000 (0.993-1.007) **PASS** | 0.985 (0.984-0.986) PASS |
| `op_ref_update` rc-hybrid | 0.996 (0.988-1.003) **PASS** | 0.983 (0.954-1.013) PASS |

Equal instructions, 0.996 of the cycles, fewer L1I misses. The change of the algorithm costs nothing in these cells on the archive of `build.rs`, which is the one #503 measures.
The old verdict on the archive of `cargo build --release` stays UNRESOLVED; it was not measured again. The owner closed the exception for the archive of `build.rs` (`../decision.md`).

## Limits

- `order` moves nothing in the ordinary archive. Other orders of it are covered by the 21 random ones of M0.
- One link per archive. A program of another size shifts the runtime as well; that is covered by the offsets of M0 and M2.
- The changes are artificial, except `prev`.
