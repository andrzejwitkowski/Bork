# #526 M1a: a rehome that only repeats the store after it is not emitted

    KEEP PROPOSED. 0.949 (0.941-0.957) of the time over the ten families, two real compilers, one archive of the runtime
    GATE A is met (upper bound at most 0.97), and B too: update 0.822 (0.807-0.836), pre-gate 0.775 (0.758-0.791). No cell FAILs
    UNRESOLVED on copies, PASS on placements: `adaptive_churn_noalloc` off, `dynamic_vec_phased` rc and rc-hybrid
    The runtime, the ABI and the verified MIR are as they were. No golden file of an existing program changed
    M1b, fields, calls, plain class: REJECTED or out of scope, they keep their rehome

Gates: `../m0/GATES.md`, unchanged. Plan of the campaign: `campaign.sh`, committed before its first run. Proof: `../m0/PROOF.md`; counterexamples: `../m0/COUNTEREXAMPLES.md`. 9.5 of the 15 minutes of `GATES.md`, nothing cut off. (The script allowed 20 when it ran, by mistake. It now stops at 15, and a run that is cut off ends with an error and makes no table.)

## What changed

- `src/mir/rehome.rs` (new, about 220 lines without its tests): reads a verified body and returns the places. Seven conditions, a closed list. What it does not know counts against the place.
- **The slot has to be a place in an object.** The first form of the pass also took `x = a` with a variable `x: Ref`. The proof covers that, the agreed scope does not, so it was taken out after the campaign. The machine code of the ten measured programs is the same with and without it, so the measurement stands.
- `src/codegen/llvm/lower.rs`: at such a place the value of the rehome is handed on as it is. The store after it is emitted as before.

The pass runs after `verify_executable_with`. T1, Conf and the safepoint rules see the MIR as it was, and nothing in them changed.

## Time

| cell | 30 copies | 21 placements | instructions |
|---|---|---|---|
| `op_ref_update` off | 0.815 (0.786-0.847) | 0.825 (0.816-0.835) | 0.836 |
| rc | 0.823 (0.796-0.851) | 0.854 (0.841-0.868) | 0.873 |
| rc-hybrid | 0.828 (0.809-0.844) | 0.858 (0.844-0.873) | 0.873 |
| `op_ref_pregate` off | 0.776 (0.753-0.795) | 0.795 (0.789-0.800) | 0.803 |
| rc | 0.773 (0.748-0.798) | 0.794 (0.788-0.801) | 0.803 |
| `adaptive_churn` off | 0.992 (0.958-1.027) | 0.979 (0.972-0.986) | 0.949 |
| rc | 0.964 (0.949-0.983) | 0.957 (0.949-0.965) | 0.962 |
| rc-hybrid | 0.946 (0.915-0.975) | 0.957 (0.949-0.965) | 0.962 |
| `http_cycle_lexical` rc | 0.994 (0.983-1.005) | 0.981 (0.974-0.988) | 0.982 |
| `repeat_decrement_phased` rc | 0.997 (0.981-1.019) | 0.978 (0.971-0.986) | 0.978 |
| `http_cycle_dynamic` rc | 0.989 (0.949-1.021) | 0.994 (0.987-1.001) | 0.997 |
| `dynamic_vec_phased` rc | 1.008 (0.953-1.065) **UNRESOLVED** | 0.997 (0.993-1.000) | 0.996 |
| `adaptive_fanout` rc | 0.982 (0.955-1.010) | 1.001 (0.989-1.012) | 1.000 |
| `adaptive_churn_noalloc` off | 0.999 (0.960-1.039) **UNRESOLVED** | 1.001 (0.991-1.013) | 1.000 |
| rc | 0.988 (0.974-0.998) | 1.004 (0.991-1.019) | 1.000 |
| `op_ref_pop` off, rc (equal objects: the noise) | 1.003, 1.001 | - | 1.000 |
| **aggregate, ten families** | **0.949 (0.941-0.957)** | | |
| *beside the aggregate:* `http_cycle_dynamic` rc-hybrid | 0.986 (0.964-1.002) | 0.999 (0.996-1.003) | 0.998 |
| `http_cycle_lexical` rc-hybrid | 0.974 (0.962-0.987) | 0.982 (0.975-0.989) | 0.982 |
| `dynamic_vec_phased` rc-hybrid | 0.999 (0.960-1.046) **UNRESOLVED** | 0.998 (0.993-1.005) | 0.996 |
| `op_ref_update` tracing | 0.850 (0.830-0.870) | 0.870 (0.857-0.882) | 0.894 |
| `op_ref_update` rc 256/64 | 0.854 (0.822-0.891) | 0.843 (0.837-0.849) | 0.849 |
| `adaptive_churn` rc 256/64, 4096/16384 | 0.958, 0.964 | 0.961, 0.967 | 0.958, 0.954 |

- Samples: 30 copies and 63 runs over 21 placements for each cell and compiler. Runs beside a busy sibling thread were repeated and dropped after four tries, as in #518. That took 5 of 4,212: `op_ref_update` off has 29 copies of the base and 62 + 62 runs over placements, `dynamic_vec_phased` rc-hybrid 61 of the base. No cell or placement is missing.
- Over the placements the aggregate is 0.953 (0.951-0.955), computed afterwards, with `op_ref_pop` set to 1. The gate stays on the copies.
- **The gain is where a program mostly assigns converted locals.** Update and pre-gate give nearly all of it, `adaptive_churn` a little. The other seven families are level, 0.98-1.01.
- Spread over the placements: `op_ref_update` off 1.3% -> 2.6%, rc 2.7% -> 2.8%; the others within 1-2%, as before.
- Peak RSS between -28 and +100 KB (gate 1 MiB or 5%). Pauses as before. Compile time: see below. The machine code of the measured programs is 0-22% smaller.
- `hcycle` and `fanout` rc, UNRESOLVED on copies in M0, PASS here. Those verdicts belong to M0 and stay there.

**The prototype and the compiler.** M0 had taken the calls out of the LLVM IR by hand. The compiler now emits the same machine code, byte for byte, in all ten programs (`objects.py`). The numbers above are nevertheless a new measurement of the compiler's own objects and not those of M0.

## What goes away

`objects.md`: in the measured programs one drop goes with every rehome that goes; all stores and clones stay. Per round: `op_ref_update` and `op_ref_pregate` 10 -> 6 calls for references, `adaptive_churn` 6 -> 4. Each rehome that goes is one classification (two lookups) and one release (one lookup, and one in the candidates after the gate). Counted with the objects of the two compilers:

| program | rehomes a round | lookups, off | lookups, rc | borrows of the runtime, rc |
|---|---|---|---|---|
| `op_ref_update` | 2 -> 0 | 25 -> 21 | 35 -> 30 | 28 -> 25 |
| `op_ref_pregate` | 2 -> 0 | 29 -> 23 | 29 -> 23 | 24 -> 20 |
| `adaptive_churn` | 1 -> 0 | 46.6 -> 43.6 | 81 -> 77 | 61 -> 59 |
| `http_cycle_lexical` | 3.1 -> 2.1 | 102.9 -> 99.8 | 173.8 -> 169.7 | 129 -> 127 |
| `http_cycle_dynamic` | 33 -> 22 | 993 -> 960 | 11,752 -> 11,708 | 1,171 -> 1,149 |
| `dynamic_vec_phased` | 92 -> 62 | 2,673 -> 2,583 | 24,790 -> 24,671 | 3,197 -> 3,137 |
| `repeat_decrement_phased` | 19 -> 13 | 519 -> 501 | 790 -> 765 | 655 -> 643 |
| `adaptive_churn_noalloc`, `adaptive_fanout`, `op_ref_pop` | as before, in the loop | | | |

Cycles over the placements: `op_ref_update` 0.821-0.856, `op_ref_pregate` 0.792-0.794, `adaptive_churn` 0.956-0.976, the others 0.976-1.005 (`tables.md`). An assignment whose target owns the slot has one lookup less to save, since that handle holds no lease.

## The cost of the pass

The first form searched the whole body for every place, and followed a chain of copied locals recursively. In review the owner asked how that scales. It did not:

| one function with | statements | first form: visits, time | now: visits, time |
|---|---|---|---|
| 100 assignments of one local | 356 | 141,335, 3.1 ms | 1,151, 0.04 ms |
| 1,000 | 3,056 | 12.2 million, 140 ms | 10,151, 0.27 ms |
| 10,000 | 30,056 | not run | 100,151, 3.1 ms |
| a chain of 100 copied locals, each assigned | 656 | 6.8 million, 100 ms | 2,251, 0.06 ms |
| 1,000 | 6,056 | **6,079 million, 53 s** | 21,151, 0.58 ms |
| 10,000 | 60,056 | not run | 210,151, 3.4 ms |
| 10,000 assignments from a field: none qualifies | 30,056 | not run | 90,148, 1.3 ms |
| 10,000 stores without a conversion, and one with | 20,056 | not run | 70,151, 0.6 ms |

A visit is one look at a statement; the pass alone, release build, one run each.

- **Now:** one look for the shape. Only if it is there, two passes over the body note for every local how often it is mentioned, what speaks against it and which other local it depends on; then the good news goes from local to local. No search per place, **no recursion** (it was as deep as the chain), no budget: the work is at most four visits for each statement and local, and `the_work_is_linear_in_the_body` counts them for 100, 1,000 and 10,000.
- Locals that depend on each other in a circle never qualify, as before. Nothing else changed: both forms give the same LLVM IR for all 474 programs, up to the order in which any two runs of any `bork` differ.
- **The whole compiler**, one run each: 1,000 assignments of one local 1.9 s before #526, 0.9 s now; a chain of 1,000 locals 5.6 s and 2.9 s (over 40 s with the first form); 1,000 assignments without a conversion 0.75 and 0.73 s. It is faster than before, as LLVM has fewer calls to work on.

## The same behaviour

| check | result |
|---|---|
| **two compilers, one runtime, 481 programs** (all 474 of `programs/build` and seven measured ones) under `off`, `tracing`, `rc`, `rc-hybrid` and EAGER, K = 1 and WORK = 0 set by the script (`differ.py`, `differ-corpus.tsv`, `differ-measured.tsv`) | **both compilers build all 481, 481 the same, 0 FAIL.** The same exit, output, words on stderr and collector totals. Only the four counters that M0 predicted may be lower, and are: the epoch, its invalidations, those by an attribution, and `adaptive_backward`. Not compared: the capacity of the tables and `meta_bytes`, which depend on the seed of the maps, and times. For WORK > 0 stand the runtime tests of M0. Anything else is a FAIL and exit 1: a program that only one of them builds, or neither, a time out, another counter, a missing program. 24 tests with fake compilers, one fault each (`test_differ.py`) |
| the new program `conversion_store.bork`: older and newer locals, the same target again, the owner as its own target, a variable, `None`, a target that is gone, a chain that dies with the old value, cycles | its expected output was written by the old compiler. 15 of its 16 rehomes go; the one that converts for a local stays |
| LLVM IR, 75 programs with references: rehome calls against the places the pass names | exactly those are gone |
| programs through `bork build` in both runtimes, with `BORK_LEASE_AUDIT`, EAGER, `-g` | 176 pass |
| `mir` and code generator, with the tests of the pass | 480 pass |
| golden files | only the lines of the new program are new |
| mutations of the seven conditions (`mutations.txt`) | 32 of 32 caught |
| the counterexamples of M0 (plain class, field as the source, WORK = 0) | permanent tests of the runtime |

**With WORK > 0** a collection may come later, as accepted: `../m0/README.md`.

## Limits

- 2 of 154 rehomes in `programs/build` qualified before the new program was added. A local filled by a call, a field and a parameter as the source, and a variable as the slot, keep their rehome.
- Not measured: `pgo`, the `paged` allocator, another processor. The full campaign is #503.
