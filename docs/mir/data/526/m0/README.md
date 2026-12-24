# #526 M0: may the rehome before a store go?

    CONTINUE with M1a: adaptive class, source a local, adjacent statements
    PROOF: holds for M1a (`PROOF.md`), checked on the whole sequences in 272 cases x 7 configurations and on random programs, with the ledger and the `Full` oracle
    ESTIMATE: 0.947 (0.940-0.954) of the time over the ten families. Gate A (at most 0.97) is met, no cell FAILs
    M1b (allocations in between): DROPPED. Best family 0.976 (0.964-0.988), asked for: an upper bound of at most 0.97
    UNRESOLVED on copies, PASS on placements: `http_cycle_dynamic` rc, `adaptive_fanout` rc
    No production code yet. The owner decides about M1a

Plan: `docs/superpowers/plans/2026-12-24-526-rehome-store.md`. Gates: `GATES.md`, committed before the first timed run. What must not be optimized, and what WORK = 0 means: `COUNTEREXAMPLES.md`. 9 of 15 minutes used, nothing cut off.

## Which places

`sites.py` checks every premise on the MIR text.

| | measured programs (11) | `programs/build` (473) |
|---|---|---|
| rehomes | 34 | 154 |
| the result goes elsewhere | 15 | 136 |
| **qualify for M1a** | **14** | **2** |
| fail only because they are not adjacent | 4 | 0 |
| not adjacent, with more than allocations in between | 1 | 0 |
| the source is a local that holds the result of a call | 0 | 14 |
| the source is a field | 0 | 1 |
| the plain class | 0 | 1 |

- **In the measured programs the premise about the source costs nothing:** every adjacent place meets it.
- **The corpus gains little.** Most of its stores with a conversion take a local filled by a call, `val root = make()`. Every return of a reference that was seen goes through a rehome into the result sink (99 of 99), so such a local would most likely qualify. Showing it needs an argument across functions, which is out of scope (D4). They keep today's code.
- A same-typed assignment (`Ref` to `Ref`) has no rehome today and is not touched.

## What goes away

One classification, one lease taken and released, two calls for each assignment that qualifies. Per round:

| program | rehomes left | calls into the runtime for references | lookups, off | lookups, rc |
|---|---|---|---|---|
| `op_ref_update` | 2 -> 0 | 10 -> 6 | 25 -> 21 | 35 -> 30 |
| `op_ref_pregate` | 2 -> 0 | 10 -> 6 | 29 -> 23 | 29 -> 23 |
| `adaptive_churn` | 1 -> 0 | 6 -> 4 | 47 -> 44 | 81 -> 77 |
| `http_cycle_lexical` | 3 -> 2 | 18.5 -> 16.4 | 103 -> 100 | 174 -> 170 |
| `http_cycle_dynamic` | 33 -> 22 | 188 -> 166 | 993 -> 961 | 11,752 -> 11,708 |
| `dynamic_vec_phased` | 92 -> 62 | 519 -> 459 | 2,674 -> 2,583 | 24,790 -> 24,670 |
| `repeat_decrement_phased` | 19 -> 13 | 106 -> 94 | 519 -> 501 | 789 -> 765 |
| `adaptive_churn_noalloc`, `adaptive_fanout` | only outside the loop | | | |
| `op_ref_pop` | none qualifies | | | |

## Time, `Ra` / `T`

| cell | 30 copies | 21 placements | instructions |
|---|---|---|---|
| `op_ref_update` off | 0.818 (0.790-0.851) | 0.821 (0.816-0.827) | 0.836 |
| rc | 0.828 (0.806-0.847) | 0.867 (0.854-0.880) | 0.873 |
| rc-hybrid | 0.874 (0.847-0.905) | 0.864 (0.849-0.880) | 0.873 |
| `op_ref_pregate` off | 0.774 (0.742-0.807) | 0.775 (0.759-0.789) | 0.803 |
| rc | 0.764 (0.735-0.792) | 0.777 (0.757-0.792) | 0.803 |
| `adaptive_churn` off | 0.950 (0.911-0.984) | 0.982 (0.974-0.990) | 0.949 |
| rc | 0.947 (0.919-0.973) | 0.958 (0.947-0.969) | 0.962 |
| rc-hybrid | 0.938 (0.903-0.974) | 0.958 (0.948-0.968) | 0.962 |
| `http_cycle_lexical` rc | 0.989 (0.977-1.001) | 0.980 (0.972-0.988) | 0.982 |
| `repeat_decrement_phased` rc | 0.994 (0.977-1.018) | 0.986 (0.978-0.995) | 0.977 |
| `dynamic_vec_phased` rc | 0.976 (0.948-0.992) | 0.994 (0.989-0.999) | 0.996 |
| `http_cycle_dynamic` rc | 0.999 (0.953-1.042) **UNRESOLVED** | 0.997 (0.992-1.001) | 0.997 |
| `adaptive_fanout` rc | 1.014 (0.984-1.048) **UNRESOLVED** | 0.998 (0.991-1.004) | 1.000 |
| `adaptive_churn_noalloc` off, rc | 0.988, 0.977 | 1.004, 0.997 | 0.999, 1.000 |
| `op_ref_pop` off, rc (equal objects: the noise) | 0.995, 1.002 | - | 1.000 |
| **aggregate, ten families** | **0.947 (0.940-0.954)** | | |

- **Two families make the gain:** update 0.839 and pre-gate 0.769, then churn 0.945. They are the programs that do little but assign. In programs with real work around it, 0-2%.
- **How large is the noise?** In `op_ref_pregate`, `adaptive_churn`, `dynamic_vec_phased`, `repeat_decrement_phased` and `adaptive_fanout` the objects of M1a and M1b are the same file, and still the copies give 0.990-1.037 between them; the aggregate of M1b against M1a, mostly equal programs, is 1.008. So a single cell on copies is good to about 4% and the aggregate to about 1%. The upper bound of 0.954 is further from 0.97 than that. The placements give 0.997-1.007 for the same five.
- **Two more views of the aggregate, computed afterwards; the gate stays on the 0.947:** over the placements, with `op_ref_pop` set to 1, 0.952 (0.949-0.954). `Rb` against `T` on copies, a second draw of mostly the same programs, 0.955 (0.947-0.963). All three are under 0.97 with their upper bounds.
- Peak RSS: between -96 and +88 KB. Pauses as today.
- **M1b against M1a:** `http_cycle_lexical` 0.976 (0.964-0.988) on copies and 0.981 (0.973-0.988) on placements. All others are level on the placements, 0.992-1.007. On copies nine of its cells are UNRESOLVED: `op_ref_update` rc, `op_ref_pregate` off and rc, `adaptive_churn` off and rc, `adaptive_churn_noalloc` off and rc, `dynamic_vec_phased` rc, `op_ref_pop` off; in most of them the two objects are the same file. It misses its gate, and the opening of the gate and the charging of allocations would have to be proven for it.

**How good is this estimate?** The programs are the IR that `bork build` dumps, with the calls of the chosen places taken out, through one `opt` and one `llc`. The unchanged one has the machine code of `bork build`. All link one archive of the runtime. The compiler was not changed.

## When a collection comes

- WORK = 0: the same arenas at the same steps, under `tracing`, `rc`, `rc-hybrid` and EAGER.
- K alone: the same.
- 256/64, a loop of 30,000 assignments with a dead cycle now and then: a cycle waits 14.2 rounds on average instead of 13.5, at most 29 instead of 19. Under `tracing` 957 analyses instead of 1,392.
- 4096/16384: no difference in that loop, K decides there.
- Nothing is left after a forced collection, and every step agrees with the model.

## Tests

New, 5: `rehome_store_tests.rs` (the whole state after both sequences; long loops; the two counterexamples) and `conversions_without_the_rehome_collect_the_same` in `collector_tests.rs`.

| suite | result |
|---|---|
| runtime, ordinary and release | 427 + 15 pass in each |
| runtime with the ledger, the audit and the `Full` oracle | 490 + 25 pass |
| the runtime itself | no function changed; the archive differs in line numbers, as `arena.rs` names the new test file |

## Recommendation: CONTINUE

M1a: a pass that reads the verified MIR and returns the places, used by the code generator. No change of the runtime. To do there: a negative test for every premise, a check of the IR for exactly the calls that go, mutations, and the qualification under the gates of `GATES.md` with two real compilers.

**What speaks against it:** the 5% come from two families that do little but assign, and from `adaptive_churn`. In the corpus 2 of 154 rehomes qualify. Whoever writes `Ref` locals gains nothing, since that path has no rehome. So M1a is a small pass with a proof, for a pattern the benchmarks have and real programs may or may not have.

**Not measured:** other K/WORK for time, `pgo`, the `paged` allocator, another processor.
