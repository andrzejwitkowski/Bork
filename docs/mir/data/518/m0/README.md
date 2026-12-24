# #518 M0: redundant lookups and the cost of hashing `ArenaId`

    RECOMMENDATION: CONTINUE with M1a, M1b and a capped M1c, then M2. Accepted by the owner on 2026-12-24 (section 11)
    M1 (fewer lookups):          aggregate 0.806 (0.801-0.812) of today's time, 26-46% fewer hashes in every program with references
    M2 (cheap hash) after M1:    a further 0.744 (0.739-0.750); both together 0.600 (0.596-0.604)
    CONDITION FOR M1c:           fourfold growth without a cap FAILS the memory gate at 240,000 arenas (+8.8 MB, 5.5%)
    CONDITION FOR M2:            every map needs a seed of its own. One seed per domain makes the opening of the gate superlinear
    FOUND BESIDE THE PLAN:       reserving room at the gate opening (-22 to -70% of that pause); one hash instead of two when S grows (-6 to -8% in large analyses)

One shared Zen 5, one measured process at a time, 22 of 30 minutes used. Definitions, fixed before any timing: `GATES.md`. All tables: `tables.md`, `counts.md`, `hash-dist.md`. Hashes and tools: `MANIFEST.txt`.
Base bb07167, CI green. The base archive rebuilt by hand is the one of `build.rs` to the byte. The variants are one throwaway patch with switches (`variants.patch`); it rebuilds the measured archives to the byte.

## 1. How many lookups can go?

Hashes per iteration, all maps, growth included (`counts.md`, 21 cells):

| cell | today | M1a | M1b | M1c | M1 | M1 / today | borrows of `RUNTIME` |
|---|---|---|---|---|---|---|---|
| `op_ref_update` off | 38 | 28 | 37 | 38 | 27 | 0.71 | 33 -> 22 |
| `op_ref_update` rc | 54 | 44 | 47 | 54 | 37 | 0.69 | 41 -> 28 |
| `op_ref_pregate` | 61 | 33 | 61 | 61 | 33 | 0.54 | 45 -> 24 |
| `op_ref_pop` | 125 | 87 | 125 | 125 | 87 | 0.70 | 111 -> 75 |
| `adaptive_churn` rc | 123 | 96 | 109 | 123 | 82 | 0.67 | 89 -> 63 |
| `adaptive_churn_noalloc` rc | 140 | 109 | 122 | 140 | 91 | 0.65 | 117 -> 87 |
| `http_cycle_dynamic` rc | 18,827 | 18,779 | 15,795 | 16,426 | 13,346 | 0.71 | 176 -> 132 |

The preliminary counts of the plan hold: 54, 38, 122 (123 here), 121 (125 here); growth of S is 19% of all hashes in `http_cycle_dynamic` (3,579 of 18,827), not 1/4.

- **M1a holds: seven lookups become two**, and five borrows (six with a collector) become one. Three exceptions: the edge that opens the gate (once), a scoped target, and a source deeper than its target. There today's walk costs two lookups per level; one is enough.
- **M1b holds at every place that asks D.** See section 4.
- **M1c: a small fixed reservation is useless.** At K/WORK 1/0 S has either 1-3 members or thousands; only batches (256/64) make sizes between. A reservation by the number of candidates (2-4) would do no more; it was not built. Remembering the last S fails where small and large ones alternate (`http_cycle_dynamic`). Growing fourfold instead of twofold removes two thirds of the moves in both programs and asks for nothing up front.

## 2. Time

30 rounds of fresh copies, paired. The random orders (21 other placements of the code, `tables.md`) agree within 3 points in all six cells.

| cell | M1 / today | M2 after M1 | both / today |
|---|---|---|---|
| `op_ref_update` off | 0.809 (0.786-0.832) | 0.735 | 0.595 |
| `op_ref_update` rc | 0.794 (0.779-0.810) | 0.727 | 0.577 |
| `op_ref_pregate` rc | 0.659 (0.645-0.672) | 0.694 | 0.457 |
| `op_ref_pop` rc | 0.838 (0.818-0.859) | 0.693 | 0.580 |
| `adaptive_churn` rc | 0.841 (0.823-0.860) | 0.737 | 0.620 |
| `adaptive_churn_noalloc` rc | 0.823 (0.810-0.837) | 0.777 | 0.640 |
| `http_cycle_dynamic` rc | 0.796 (0.775-0.823) | 0.743 | 0.592 |
| `http_cycle_lexical` rc | 0.816 (0.803-0.829) | 0.776 | 0.633 |
| `dynamic_vec_phased` rc | 0.834 (0.813-0.866) | 0.735 | 0.613 |
| `adaptive_fanout` rc | 0.831 (0.813-0.849) | 0.757 | 0.629 |

- **All 23 cells PASS** the 3% gate in the main matrix. No FAIL in time in any program.
- The five cells with another K/WORK are outside the aggregate. Three of them last 8-13 ms and weigh little: their spread reaches 127%, and the check of the sibling thread hardly works in so short a run.
- Rejected and repeated because of a busy sibling thread: 64 runs of the main matrix, 24 of the random orders. Dropped after four tries: 5 and 0 (about 2,800 and 1,500 runs).
- Steps alone: M1a 0.66-0.90 in seven cells. M1b (six cells) 0.92-0.96, but `adaptive_churn` 1.012 (0.995-1.031) UNRESOLVED (cycles 0.970). M1c 0.92 in the two programs with large S, no effect elsewhere.
- Not an effect of moving code about: the rewritten source with all switches off runs at 1.000-1.013 of today (`T`).
- `arena_baseline` over 12 offsets: B 1.001 (0.946-1.058), D 0.999, **UNRESOLVED**, because the program itself moves by 18% with its placement. Same number of instructions; it runs none of the changed code.

## 3. What is left for M2?

SipHash itself (`hash_one`) takes 18.5-28.2% of the cycles today (the plan said 18-29%) and 13.6-32.1% after M1. Replacing it saves more than that share, because the call and its spills go as well.
So M2 keeps far more than the 3% it needs: 16-31% per cell on top of M1.

## 4. M1b: is `v in D` the same as "alive and dynamic"?

D exists only once the gate is open. **That is what the control cannot tell**, so the test for `members` stays; only the lookup of the arena goes.

| moment | control | D | an event can fall between? |
|---|---|---|---|
| creation (`new_control`) | inserted alive | inserted just before, same borrow | no |
| gate opens | unchanged | filled from the controls, same borrow | no |
| retain, release, rehome, move | state and mode unchanged | unchanged | - |
| release to zero (`destroy_control`) | Destroying first | removed in the next borrow | no, only the epoch hook runs |
| `destroy_set`, phases 0 and 1 | Destroying in phase 1 | removed in phase 0 | no, drops start in phase 2 |
| drops, recycling, freed control | Destroying, Dead, gone | absent | equal throughout |
| `off` | as above | as above, maintained after the gate | - |

`mode` never changes after creation. **Checked, not only read:** an assertion compared both answers at every event, at every target of an analysis and for every candidate the analysis starts from, in all runtime tests with their random graphs, and in the lease oracle on the debug runtime. It never fired, except in tests that take an arena out of D by hand; for those (`membership_mut`) it was then switched off. The candidate filter met 3,019 arenas that had left D since they were buffered, the transitional case, and both answers agreed on every one.
One of those tests (`rejected_event_outside_d_counts_pressure_without_creating_generation`) checks today's behaviour for such a broken D and has to be rewritten in M1b. D itself stays: a Full uses its index, and removal needs it.

## 5. Is the new hash good enough?

| | lookup, hit / miss ns | groups per miss, worst seed | verdict |
|---|---|---|---|
| SipHash (today) | 12.5-16.4 / 7.1-9.1 | 1.28 | baseline |
| **splitmix64 finalizer** | 8.4-13.5 / 1.5-2.1 | 1.32 | **chosen**: collisions like SipHash in all 9 key sets |
| folded multiplication | 7.4-12.2 / 1.5-1.7 | 2.28 | out: bad seeds with blocks of ids |
| the same, seed in the factor | 7.4-12.2 / 1.3-1.7 | 4.38 | out |
| plain multiplication | 7.0-11.7 / 1.5-1.8 | 188 | out: quadratic for steps of 2^10 and more |

(3,000 keys in 4,096 places; ideal is 1.) The mixer already exists in the runtime (`SetIdentity`), and the seed can come from the generator the standard maps use.

## 6. Does the opening of the gate scale?

Nanoseconds per arena; the second size is 60% of a power of two, where the table is fullest while it is copied:

| | 9,830 | 1,258,000 | verdict |
|---|---|---|---|
| today | 37.4 | 46.3 | linear apart from the caches |
| today + room reserved | 18.8 | 36.0 | faster, and 25 MB less peak memory |
| cheap hash, **one seed per domain** | 37.2 | **94.4** | **FAIL, superlinear** |
| cheap hash, one seed per map | 26.0 | 37.3 | as today |
| cheap hash, one seed per domain, room reserved | 14.2 | 18.7 | as today |

With one seed the source is read in exactly the order in which the growing copy collides. Powers of ten hide it: they happen to fill the table to 48%. The model predicted it, the archive confirmed it.
Work of today's opening: every arena is hashed 2.2-2.8 times and the table grows 10 times for 1,000 arenas, 20 times for a million. With room reserved it is one hash each and one allocation. No lookups besides.

**So the seed belongs to the map, not to the domain** (decision D1 left both open), and the reservation is worth having with today's hash already: it is one line.

## 7. Memory and pauses

- Peak RSS: at most +176 KB in the programs without a large S.
- **Fourfold growth without a cap FAILS the memory gate.** `adaptive_fanout` with other sizes of S: 100,000 arenas +2.4 MB (4.1%), 240,000 **+8.8 MB (5.5%)**, but 57,000 and 120,000 next to nothing: it depends on where the table happens to stand. The first measurement had passed only by its size.
  M1c may go on only with a cap that keeps the spare table under 1 MiB. The gain was measured at S = 3,000, far below such a cap; that has to be confirmed in M1c.
- Pauses, p50: `http_cycle_dynamic` 207 -> 167 us (M1) -> 124 us (both), `dynamic_vec_phased` 214 -> 172 -> 128.
- A million live arenas, a request with a dead cycle of two: p50 1.02 -> 1.01 us (M1) -> 0.87 us, peak RSS equal. The locality of #501-#512 and #502 is kept.
- One pause looked 13% longer with M1 (`repeat_decrement_phased`, 7 runs). On 30 fresh copies it is 10.85 against 10.89 ms: noise.

## 8. Gain against complexity

| step | gain | size and risk | recommendation |
|---|---|---|---|
| M1a `create_in` | 10-34% of whole programs, also `off` and before the gate | about 90 lines; order of checks and of the gate must be kept | **CONTINUE** |
| M2 `split`, seed per map | 16-31% after M1 | about 40 lines, internal ids only | **CONTINUE** after M1 |
| room at the gate opening | 22-70% of that one pause, less memory | 2 lines | outside the plan; **add to M1c** |
| M1b | 4-8%, `adaptive_churn` UNRESOLVED | small; needs the table above and one rewritten test | **CONTINUE** |
| M1c fourfold growth | 8% with large S | about 10 lines; **as measured it fails the memory gate** | **REWORK**: only with a cap |
| one hash for "look up, insert" in S | 6-8% with large S, measured on top of M1 | about 15 lines | outside the plan; **add to M1c**, for S only: in the candidate buffer two protected cells are UNRESOLVED (1.024, 1.015) |
| no D under `off` | 9% in `adaptive_churn` off | forced collections in the tests run under `off` and need D | not in #518, unless wanted |

## 9. Tests

On the variants, ordinary runtime / debug runtime (lease oracle and audit included). In the debug runtime M1a is switched off, because its ledger hooks sit between the old steps; **M1a has therefore not been checked against the ledger yet**.

| variant | ordinary | debug |
|---|---|---|
| rewritten source, no switch, all three comparisons on | all pass (393 + 15) | all pass (457 + 24) |
| M1 | all but the test of section 4 (392 + 15) | all but the same (456 + 24) |
| M1 + M2, as measured | all but the same (392 + 15) | all but the same (456 + 24) |
| "one hash" alone; folded hash alone | all pass; all pass | NOT_RUN |
| no D under `off` | aborts: forced collection without D | aborts |

## 10. What the result depends on

The same archives with the random keys fixed from outside (`seed.c`, `seed.py`), against copies and code placement; tables in `tables.md`.

- **Seed of the hash maps:** 16 seeds spread the time by 0.3-1.5% (standard deviation, noise included), at most 1.1% of it due to the seed. The slowest seed was 1.045 of the median (`op_ref_update`, D). Instructions change by at most 0.025%. D is not more sensitive than SipHash in a way these runs could show.
- **Placement of the code:** 21 orders spread the ordinary and the M1 archive by 0.4-2.0%, D by 0.7-2.7%. The slowest order of M1 against the *fastest* of today is still 0.869, that of D against the fastest of M1 0.827. No gain here depends on a lucky placement.
- **The file:** single runs of 30 identical copies spread by 1.4-15.3%, the slowest 1.71 times the median (`op_ref_update` off, D). It is the largest source, known from #517, and the reason for medians and pairs. Whether D has more slow files than today was not studied.
- `arena_baseline` depends on nothing else but the placement of its own loops (18%). It stays UNRESOLVED.

## 11. Decisions of the owner, 2026-12-24

M1a and M1b accepted. M1c only with bounded growth, together with the reservation at the gate opening and the single hash for S (not for the candidates), in commits of their own and measured apart. M2 accepted in direction: splitmix64 with a random seed per map, KEEP decided by its gain over the finished M1. **Rejected:** one seed per domain; fourfold growth without a cap.
These numbers qualify throwaway variants. They are no qualification of the production code that follows; that is measured again.

## 12. Limits and open cells

- UNRESOLVED: `arena_baseline`; M1b alone in `adaptive_churn`; "one hash" and "no D" in `op_ref_update` and `adaptive_churn` rc (1.024, 1.015).
- NOT_RUN: PGO (section 24 of the plan, after M1 and M2), the `paged` allocator, another processor, the compiler's own test suite.
- Changed against the plan: `adaptive_phased` does not exist, `repeat_decrement_phased` stands for it; `op_ref_pregate` is new. After the gates were written: the seed per map, and the table sizes of section 6 (both noted in `GATES.md`).
- The copies of the main matrix share one link; the random orders cover placement, for six cells. Cells of 8-13 ms (other K/WORK) have wide intervals.
- `bork` was not rebuilt here. It is the binary of the same source tree from #517; it only makes the program objects.
- Rehome followed by store still classifies twice (4 calls of `create_in` for 2 assignments in `op_ref_update`). That is the separate issue of D3.

## Reproduce

The comparison in the candidate filter is a patch on top (`candidate-filter.patch`). `M=<work dir>`, `$M/v/exp` = a copy of `crates` with `variants.patch`, `$M/shim/clang` from #517. `variants.sh` (all archives with their switches; run on a fresh copy it gave the same bytes for all 14), `m518.py objects`, `m518.py count count-A`, `campaign.sh link`, `campaign.sh run`, `m518.py gate`, `pause.py`, `hashq dist|time`, `tests.sh`.
