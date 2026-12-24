# #518 M1c: how the tables of D and S get their room

    KEEP proposed for all three steps, in the bounded form
    G  room for D when the gate opens:     that pause 25-65% shorter, up to 36% less memory at its peak. Nothing else changes
    E  one hash for a new member of S:     0.943 and 0.957 where S is large
    R  S grows in steps of four, bounded:  0.917 and 0.959 where S is large
    ALL THREE: 0.870 and 0.916 where S is large, 1.000-1.009 elsewhere (21 placements, seven cells, all PASS). Memory PASS at all nine sizes
    UNRESOLVED: `arena_baseline`; over copies `adaptive_fanout` rc and the program of `Full`s; two steps alone, listed below. PGO: NOT VALIDATED

Archive of `build.rs`, layout `none`, one Zen 5. Against the parent, with M1a and M1b. Gates and method: `../m0/GATES.md`, unchanged; the plan of the measurement was fixed in `campaign.sh`. Data: `tables.md`, `*.jsonl.gz`, `MANIFEST.txt`.

## The three steps

One commit each, each measured alone on the parent and all together.

- **G, the gate.** The table of D is reserved from the number of controls before it is filled. Then it gives back what the arenas outside D (lexical ones, dead ones with a control) had asked for, because D stays as long as the domain. Every arena is hashed once instead of 2.2-2.8 times.
- **E, one hash.** The closure asks S for a target and, if it is new, puts it in: one `entry` instead of a lookup and an insertion. Only for S. The candidate buffer is as it was.
  A table that is full to the last place takes the old way: look, judge the target, make room, insert. `entry` would make room before anyone knows that the target joins.
- **R, bounded growth.** Nothing says how large S gets. Its table grows from 3 places to 14, 56, 224, 896, 3,584, 14,336 and 57,344, and from there it doubles, as the map does by itself. That moves 1,193 members instead of 3,577 for S = 3,000.

**The bound.** A step of four may end at 65,536 places at most. The room that a doubling table would not have is then 32,768 places of 17 bytes, 544 KiB, at any size of S: a test compares the two at every size up to 300,000. M0 had no bound and failed the memory gate.

**A small analysis does not know the size of D.** The step depends on S alone. A test compares hashes and table for S = 2 with nothing else in D and with 5,000 arenas. With a million live arenas a request with a dead cycle takes 1.02 us at p50 (1.05 before). Right after an analysis of N arenas a cycle of two takes 3 to 9 us, more after a large one, in both archives: the caches are cold.

The order of S, and so of the garbage and of the drops, is unchanged: targets join in the order in which edges find them, as before.

## Time, all three steps

| cell | hashes per iteration | 30 copies | 21 placements |
|---|---|---|---|
| `http_cycle_dynamic` rc | 15,746 -> 10,365 | 0.878 (0.866-0.897) | 0.870 (0.867-0.873) |
| `dynamic_vec_phased` rc | 29,148 -> 20,106 | 0.920 (0.892-0.956) | 0.916 (0.911-0.919) |
| `adaptive_fanout` rc | 77 -> 75 | 1.021 (0.991-1.054) **UNRESOLVED** | - |
| `op_ref_update` rc | 35 -> 35 | 1.009 (0.995-1.022) | 1.001 (0.990-1.013) |
| `op_ref_update` off | 25 -> 25 | 0.983 (0.956-1.006) | - |
| `adaptive_churn` rc | 81 -> 81 | 0.994 (0.981-1.003) | 1.000 (0.995-1.006) |
| `adaptive_churn_noalloc` rc | 88 -> 88 | 0.981 (0.968-0.995) | 1.000 (0.990-1.010) |
| `http_cycle_lexical` rc | 170 -> 170 | 1.006 (0.986-1.026) | 1.009 (1.001-1.019) |
| 5,404 `Full` (tracing) | - | 1.021 (0.994-1.049) **UNRESOLVED** | 1.000 (0.996-1.004) |

- No cell FAILs. Of the protected cells `op_ref_update` off, `adaptive_churn` and `adaptive_churn_noalloc` PASS; `op_ref_pop` and `op_ref_pregate` never open the gate, so none of this code runs there, and they were not measured.
- `adaptive_fanout` is **UNRESOLVED**: 0.8% fewer instructions, 0.997 of the cycles, but it was measured over copies only and they spread by 9%. The form before the correction was 0.996 (0.967-1.026) PASS. The verdict is that of the final form.
- The program of `Full`s is UNRESOLVED over copies and PASS over the placements, 1.000 with 0.9% more instructions: a `Full` has no use for any of this and runs through the larger closure.

## The steps alone

Copies / placements, from an earlier run with a parent of its own. G, E and R have not changed since; the correction concerns R on top of E.

| cell | G | E | R |
|---|---|---|---|
| `http_cycle_dynamic` rc | - | 0.970 (0.942-1.007) / 0.943 (0.940-0.947) | 0.920 (0.907-0.935) / 0.917 (0.914-0.919) |
| `dynamic_vec_phased` rc | - | 0.968 (0.913-1.031) **UNRESOLVED** / 0.957 (0.954-0.960) | 0.930 (0.899-0.962) / 0.959 (0.956-0.961) |
| `adaptive_fanout` rc | - | 0.989 (0.961-1.017) / - | 1.001 (0.976-1.023) / - |
| `op_ref_update` rc | 1.004 (0.985-1.021) / 1.000 (0.992-1.008) | - | - |
| `op_ref_update` off | 1.013 (0.995-1.031) **UNRESOLVED** / - | - | - |
| `adaptive_churn` rc | 0.973 (0.948-0.998) / 1.004 (0.998-1.009) | - | - |
| `adaptive_churn_noalloc` rc | 0.991 (0.973-1.010) / - | - | - |
| `http_cycle_lexical` rc | 0.996 (0.977-1.015) / 0.998 (0.993-1.002) | - | - |
| 5,404 `Full` (tracing) | 1.001 (0.974-1.026) / 1.000 (0.997-1.002) | - | - |

E alone in `dynamic_vec_phased` over copies and G alone in `op_ref_update` off are **UNRESOLVED** as single steps. E and R alone were not measured in the small programs with intervals; a quick look (`first-form.md`) showed 0.995-1.010.

## Two forms that were dropped

- **The first one FAILed** in `adaptive_churn` (1.061, 1.050-1.072), `http_cycle_lexical` and `op_ref_update` rc. It also reserved the *list* of D and made it exact afterwards. That one call, which runs once in the life of a domain, makes the compiler build the shared code of `Vec<ArenaId>` differently, at about 5% in `adaptive_churn`. The list never needed it: when it grows it is copied, not hashed. Tables: `first-form.md`.
- **The second one was wrong for a full table.** Found in review, not by a measurement: with S exactly as large as its table, 3 members for instance, every edge inside S cost two hashes instead of one, and a target that stays outside S made the table grow. Then the bound of 544 KiB did not hold either. The programs here have small S of two. The test `a_full_table_grows_for_a_new_member_only` failed on it (9 hashes instead of 6).

## Opening of the gate

| arenas | before | now | memory at the peak of the opening, before -> now |
|---|---|---|---|
| 1,000 | 0.028 ms | 0.01 ms | 36 -> 0 KB |
| 10,000 | 0.26 ms | 0.13 ms | 548 -> 356 KB |
| 100,000 | 2.77 ms | 1.71 ms | 4,356 -> 2,968 KB |
| 1,000,000 | 58 ms | 41.8 ms | 69,640 -> 63,580 KB |
| 1,258,000 | 58.3 ms | 43.4 ms | 69,636 -> 44,660 KB |

## Memory

`retain.c` builds a chain of N arenas and lets one ordinary poll visit all of it, at the sizes where the tables differ most. The gate is the absolute peak of the process. The first version of the script compared the growth over the memory before the analysis; that punished G, which leaves up to 27 MB less behind when the gate opens. It was changed after the first run, before the final one, to what the gate says.

- **Peak: PASS at all nine sizes.** +568 KB (4.7%) at 14,337 arenas, just past a step of four. +304 KB at 3,000 and +220 KB at 10,000. Within 0.15 MB from 28,673 to 240,000. At a million +3.2 MB of 598 MB (0.5%); the tables are equal there, so this is unexplained, and within the gate.
- **What stays after a large analysis.** The runtime keeps nothing: the table of S dies with the analysis. The allocator keeps what the analysis had, up to 240,000 arenas, before this change as well. So the difference at the peak stays too: **568 KB more at 14,337 arenas**, 304 KB at 3,000, 64 KB at 240,000. At a million the memory goes back to the system and 0.2 MB less stays. A small analysis afterwards changes nothing.

## Pauses

p50 of `http_cycle_dynamic` 183 -> 155 us and of `dynamic_vec_phased` 187 -> 164 us. The longest pause of a run, medians of 60 copies: 666 -> 667 and 660 -> 656 us; `adaptive_churn` 20.9 -> 21.1 us. In that program one copy had a pause of 3 ms and the upper tenth began at 59 us instead of 33: the longest of 100,000 pauses is mostly the machine, and nothing in the counters explains it.
A `Full` over a million arenas: 1,209 ms (1,191-1,306) before, 1,214 ms (1,198-1,225) now.

## Tests

| suite | result |
|---|---|
| runtime, ordinary and release | 414 + 15 pass in each |
| runtime with the ledger (audit, oracle, registry, diagnostics) | 477 + 25 pass |
| programs through `bork build`: `trigger_safepoint`, `adaptive_publication`, `adaptive_refs`, `adaptive_analyses`, `adaptive_shapes`, `adaptive_timing`, `store_registration`, `debug_build`, and the corpus of `programs`, in both runtimes, with `BORK_LEASE_AUDIT` and EAGER | 176 pass, 0 fail |
| left to CI | goldens, `mir_*`, `parser`, `layout`, `executable_gate*`, the rest of the workspace |
| mutations (`mutations.txt`) | 20 of 20 caught: 9 of performance, 11 of correctness |

New in `arena/table_tests.rs`: the gate hashes every arena once; D keeps no room for arenas outside it; a full table grows for a new member only; exact hashes of a growing S; the bound on its spare room; a small analysis beside a large D. In `membership_tests.rs`: a target whose control is broken does not enter S (one mutation had survived without it).

Not measured: the time of `rc-hybrid` (mandatory in the final, targeted qualification of #518), other K/WORK, the `paged` allocator, another processor. The full campaign is #503.
