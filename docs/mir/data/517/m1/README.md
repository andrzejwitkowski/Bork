# #517 M1: `--layout` and `align`

    CORRECTNESS: targeted tests pass, 13 of 13 mutations detected
    GATE (3%): PASS in every measured cell
    RECOMMENDATION: KEEP as an option for x86-64. `default` stays `none`
    STABILITY OF THE RUNTIME: not a goal of `align` and not changed by it

Zen 5 only, shared desktop. Method, tools and most measurements: `../m0`.

## What it does

- `bork build --layout=none|default|align [--layout-strict]`. The layers are a static list (`src/codegen/layout`); a request is resolved before the build, and a skipped layer is reported or, with `--layout-strict`, an error (exit 2).
- `align` puts `llvm.loop.align = 64` on the latches of every loop of the optimised module. No global LLVM option, no aligned functions, nothing in the runtime.
- Loops are found through dominators, as LLVM does. Left alone, without a message: cycles with several entries, loops that share a latch, loops whose latches carry different ids, and loops that already have an alignment. Other properties of an existing id are kept.
- `--layout` is given once, as a list; twice, or together with `--emit-mir`, is an error (exit 2). `--layout-strict` alone is allowed.
- Skipped with `-g` and on anything but x86-64. 64 bytes were chosen on Zen 5; other x86-64 processors are `NOT_RUN`, which is one reason why it is not the default.
- LLVM leaves some loops unaligned: cold ones, and loops where the padding would not pay.

## The product against M0

After the review the search for loops was made stricter. All 19 measured programs, those below included, kept their machine code to the byte, so nothing was measured again.

For all 16 programs of M0, `none` gives the same object to the byte as the compiler before this change, and `align` the same machine code as `-align-loops=64`. So the confirmation of M0 (`A:l64` in `../m0/tables.md`) holds for the product:
`arena_baseline` 0.925 (0.889-0.962), `sort_loop` 0.928 (0.895-0.964), spread 18% to under 1%; the other cells 0.990-1.005.

## Large programs with many loops

600 functions with three loops each, which call each other at random; T = iterations per entry (`m1.py`). 12 placements x 5 runs, `align` / `none` (`loops.md`, `padding.txt`):

| T | loop starts, aligned before -> after | `.text` of the program | padding | time, 95% | L1I misses M |
|---|---|---|---|---|---|
| 4 (LLVM unrolls nearly all) | 3, 0 -> 1 | 330 -> 330 KB | 2.6 -> 2.6 KB | 1.004 (1.002-1.006) | 2.75 -> 2.77 |
| 16 | 535, 124 -> 478 | 983 -> 1099 KB (+11.8%) | 57 -> 173 KB | 0.990 (0.983-0.995) | 2.39 -> 2.57 |
| 64 | 1437, 338 -> 1429 | 188 -> 234 KB (+24.4%) | 15 -> 60 KB | 1.002 (1.000-1.005) | 0.66 -> 0.63 |

- All PASS. The padding costs no measurable time, even where the code is larger than the L1I and loops are short.
- **The code of a program full of loops grows by 12-24%.** With the runtime linked in, the `.text` of the executable grows by 6.5% and 4.7%, under the 10% limit. A larger program would approach the figure of its own code.
- Such programs gain nothing either: the gain is for programs that spend their time in a few tight loops.
- Compiling the program with T=16: 6.10 s without, 6.07 s with `align` (median of 7).

## Tests

`tests/layout.rs` (command line, loops aligned in the linked program, same output, several builds in one process, `-g`) and unit tests in `src/codegen/layout`. Mutations: `mutations.txt`.
