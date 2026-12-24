# #518 M2: a hash made for `ArenaId`

    KEEP, accepted by the owner. 0.762 (0.756-0.769) of the time of the finished M1; 3% were asked for. Every cell but `arena_baseline` PASS against M1 and against bb07167, on copies and on placements
    THE WHOLE OF #518: 0.598 (0.592-0.603) of the time of bb07167
    IT IS THE HASH: the same source without it (`Dplain`) takes 0.995-1.012 of M1; the production code takes 0.998-1.008 of the prototype
    ONE GATE FAILED: D, the candidates and S alone, without the controls, 1.163-1.358 in three programs. It stays a FAIL. The owner made an exception for this
    experimental archive, not for M2: M2 is one step, all maps keyed by `ArenaId` at once, and no measured cell of it regresses
    PGO, limited control: the gain is there with a profile too, 0.416-0.597 of bb07167. NOT VALIDATED until a profile is committed
    UNRESOLVED until #503: `arena_baseline`; the six cells of the marginal cost of M1c

Gates, cells and archives: `GATES.md`, committed before the first timed run. All cells: `tables.md`. 22 of 30 minutes, nothing cut off.

## What changed

`arena/id_map.rs`: `IdMap<V>` and `IdSet` are the standard map and set with `ArenaId` for a key and the splitmix64 finalizer for a hash. The controls, D, the candidates, S, `Memo::many` and `destroy_set::seen` use them; nothing else does.
Maps with other keys, those of the ledger and the registry included, keep SipHash.

- **The seeds.**
  - Maps that are made independently get different seeds. Each takes the next value of a counter that belongs to the thread.
  - That counter starts at random (the generator of the standard maps) and goes on in fixed steps, those of splitmix64. So only the start is random: the seeds are distinct, **not independent draws**.
  - A move and `mem::take` carry the seed with the map. The empty map `mem::take` leaves behind is a new one and gets the next seed.
  - `clone` keeps the seed, as it copies the table. A map and its clone are the only two that share one. Production makes no clone, and none may be filled from its original.
  - Growth, a rebuild in place and shrinking keep it. No hash draws anything.
- **Not cryptographic.** The splitmix64 finalizer spreads the ids. It keeps nothing secret and does not withstand chosen keys, so it is for the runtime's own `ArenaId`s only.
- **`Hash` and `Eq` of `ArenaId`.** Equal ids are equal numbers. `Hash` writes this one number and `IdHasher` takes nothing else. The mixer is a permutation, so two ids of a map never have the same 64 bits.
- `SetIdentity` had the same mixer; both use one function now.

**Who copies one map into another?** Read, all iterations over a map keyed by an arena:

| place | reads | writes | |
|---|---|---|---|
| the gate, `on_gate_open` | the controls, in their order | D | **the only one in production.** The table is made for all of D first, so it does not grow meanwhile. The two maps are made independently, so it could |
| `take_work` | - | - | the candidates become S as they are, `mem::take`: no copy, the seed goes along, the empty map left behind draws one |
| `Memo::note_rc` | a `Vec` of at most 8 | `many` | not in the order of any map |
| `analyze` under `debug-runtime`, `check_internal_max`, `snapshot`, statistics | the controls | no map with this hash | |

Nothing in production clones a `Membership`: `Cow::to_mut` is called for an incremental analysis only, and that one owns its S.

## Time

Placements where there are any, otherwise 30 copies (in italics). Both, and the intervals, are in `tables.md`.

| cell | M2 against M1 | #518 against bb07167 |
|---|---|---|
| `op_ref_update` off, rc, rc-hybrid | 0.703, 0.715, 0.715 | 0.554, 0.558, 0.558 |
| `op_ref_pregate` off, rc | *0.757, 0.728* | *0.478, 0.462* |
| `op_ref_pop` off, rc, rc-hybrid | *0.717*, 0.719, 0.720 | *0.581*, 0.576, 0.578 |
| `adaptive_churn` off, rc, rc-hybrid | *0.848*, 0.746, 0.741 | *0.744*, 0.626, 0.620 |
| `adaptive_churn_noalloc` off, rc, rc-hybrid | *0.734*, 0.765, 0.766 | *0.576*, 0.615, 0.612 |
| `http_cycle_dynamic` rc, rc-hybrid | 0.763, 0.738 | 0.577, 0.593 |
| `http_cycle_lexical` rc, rc-hybrid | 0.766, *0.779* | 0.630, *0.644* |
| `dynamic_vec_phased` rc, rc-hybrid | 0.767, *0.718* | 0.611, *0.620* |
| `repeat_decrement_phased` rc | *0.807* | *0.656* |
| `adaptive_fanout` rc | 0.769 | 0.633 |
| `op_ref_update` tracing | *0.796* | *0.670* |
| 5,404 `Full` (tracing) | 0.657 | 0.658 |
| `adaptive_churn` rc 256/64, 4096/16384 | *0.723, 0.690* | *0.595, 0.584* |
| `http_cycle_dynamic` rc 256/64, 4096/16384 | *0.742, 0.707* | *0.610, 0.586* |
| **aggregate, ten families** | ***0.762 (0.756-0.769)*** | ***0.598 (0.592-0.603)*** |

- The `Full`s, which gained nothing from M1, gain a third.
- `op_ref_pop` rc-hybrid got its second look: M1c against M1a + M1b is 1.000 (0.994-1.006) over 21 placements, with the same instructions. **Its status in the qualification of M1 stays UNRESOLVED**, as agreed; this is one more measurement and not a new verdict.

## Hash or moved code?

| placements, rc | `Dplain`/`M1`: rewritten source, SipHash | `D`/`Dplain`: the hash | `M2`/`D`: production against prototype |
|---|---|---|---|
| `op_ref_update` | 1.012 (1.002-1.023) | 0.701 | 1.008 (0.993-1.023) |
| `op_ref_pop` | 1.002 (0.997-1.008) | 0.717 | 1.001 (0.993-1.009) |
| `adaptive_churn` | 0.995 (0.986-1.007) | 0.750 | 0.998 (0.986-1.010) |
| `http_cycle_dynamic` | 1.000 (0.996-1.006) | 0.762 | 1.001 (0.997-1.005) |
| `dynamic_vec_phased` | 1.004 (0.998-1.012) | 0.764 | 1.000 (0.996-1.003) |

The gain is the hash. The rewriting of the source alone moves time by 1% at most and leaves the number of instructions as it is.

## Map by map

D, the candidates and S are one type, so they change together. Placements, rc:

| | controls alone | D, candidates, S alone | controls on top of the others | D, candidates, S on top of the controls | `many` and `seen` on top of all |
|---|---|---|---|---|---|
| `op_ref_update` | 0.884 | **1.222 FAIL** | 0.592 | 0.818 | 0.988 |
| `op_ref_pop` | 0.722 | **1.358 FAIL** | 0.528 | 0.993 | 1.002 |
| `adaptive_churn` | 0.866 | **1.163 FAIL** | 0.655 | 0.880 | 0.979 |
| `http_cycle_dynamic` | 0.942 | 0.894 | 0.856 | 0.813 | 0.997 |
| `dynamic_vec_phased` | 0.943 | 0.898 | 0.855 | 0.814 | 0.999 |

**The FAIL** is of the archive in which only this group has the new hash: 1.222 (1.207-1.236), 1.358 (1.347-1.373) and 1.163 (1.151-1.175). The gate asked that the group alone must not FAIL.
One of the three, `op_ref_pop`, never touches these maps and still executes 24% more instructions. So the maps are not the cause. The machine code and the decisions of the compiler show it (`inline.md`, made by `inline.py`):

| archive | who uses SipHash | `DefaultHasher::write` in the hash of an `ArenaId` | `hash_one` + `write`, instructions in the code |
|---|---|---|---|
| M1 | the maps | inlined: cost -14,500, limit 325 | 90 |
| controls alone; D, candidates, S alone | the other maps, **and the seed of the new ones** | **not inlined**: cost 510, limit 325 | 95 + 132, with a call |
| the same two, the seed drawn through the hash function of the maps | the maps | inlined: cost -14,500 | 90 |
| M2 | the seed, once per thread | not there | - |

LLVM takes 15,000 off the cost of a function with a single caller, because its only copy goes away. The seed of the new maps is made with SipHash, so in a mixed archive `write` has a second caller, loses that and stays a function of its own.
There it is compiled for inputs of any length, and every hash of an id executes 60 instructions more (`op_ref_pop`: 83 hashes and 5,026 instructions more per iteration). All lookups of the controls pay that.

As a check both archives were built once more without the second caller. This was done **after** the campaign, 21 placements x 3. **It explains the FAIL and does not turn it into a PASS:**

| | controls alone | D, candidates, S alone |
|---|---|---|
| `op_ref_update` | 0.798 (0.788-0.810) | 0.948 (0.936-0.962) |
| `op_ref_pop` | 0.715 (0.710-0.720) | 0.993 (0.987-1.000) |
| `adaptive_churn` | 0.794 (0.789-0.800) | 0.955 (0.948-0.962) |
| `http_cycle_dynamic` | 0.898 (0.894-0.901) | 0.831 (0.827-0.835) |
| `dynamic_vec_phased` | 0.898 (0.895-0.901) | 0.837 (0.834-0.841) |

**What follows from it:** M2 is not to be taken apart. All maps keyed by `ArenaId` change together, and one that went back to SipHash would bring the second caller back.

**`many` and `seen`** have no program that uses them much, so `rare.c` does, in ns per arena over 21 placements:

| | M1 | M2 without them | M2 | the two alone |
|---|---|---|---|---|
| `many`, 1000 changed arenas | 51.8 | 44.2 | 31.8 | 0.719 (0.715-0.723) |
| `many`, 100 | 51.7 | 46.0 | 34.2 | 0.742 (0.734-0.752) |
| `seen`, a dead ring of 1000 | 174.1 | 126.1 | 115.5 | 0.916 (0.913-0.919) |
| `seen`, 100 | 170.3 | 124.1 | 116.6 | 0.939 (0.934-0.945) |
| `seen`, 14 | 180.9 | 135.7 | 130.0 | 0.958 (0.950-0.966) |

Gate: upper bound below 1. Both keep the hash. Part of this gain is the effect described above: without them the archive is a mixed one too.

## Distribution, scalability, seeds, memory

- **Distribution**, tested on the production hasher with nine kinds of id sets, 3,000 and 57,000 ids: at most 1.20 groups per search on average and 1.45 for the worst seed with 3,000 of 4,096 places taken, 2.05 and 2.15 with 57,000 of 65,536. SipHash: 1.16 (worst 1.28) and 1.9 (1.97). The limits of the test lie a little above those.
- **Copying into a growing map**, 39,300 ids: 2.6 groups per id with two seeds, 9.4-9.5 with a shared one. The test asks for both, so it would notice if it stopped seeing the danger.
- **Opening of the gate**, ns per arena:

| arenas | M1 | M2 |
|---|---|---|
| 9,830 | 12.3 | 9.2 |
| 100,000 | 19.4 | 16.0 |
| 1,258,000 | 32.8 | 27.6 |

  From the smallest to the largest it grows 2.67 times in M1 and 3.00 times in M2, 12% more; the gate allowed 20%. Faster at every size, the same memory (+44,660 KB at the largest). The growth is the caches: what is left without the hash is mostly memory.
- **A million live arenas:** the `Full` over them 1,198 -> 894 ms, a request p50 1.05 -> 0.82 us, the program 4.05 -> 3.40 s, peak RSS 628 MiB in both.
- **Seeds**, 16 of them, from outside: 0-0.46% of the time is due to the seed (M1 0-0.75%), the slowest 1.012-1.016 of the median. Gate 1.5% and 1.05.
- **Peak RSS** against M1, seven cells: between -68 and +64 KB. PASS.
- **Pauses**, p50: `http_cycle_dynamic` 155 -> 118 us, `dynamic_vec_phased` 164 -> 127, `repeat_decrement_phased` 11.3 -> 8.3 ms. The longest of `http_cycle_dynamic` 0.65 -> 0.46 ms. That of `adaptive_churn`, 11 -> 21 us, is one of 100,000, and it was 21 us for M1 too in the campaign of M1.

## Placement of the code

M2 depends more on where its code lies than M1 does, in the small programs. Spread over 21 placements (standard deviation; the slowest against the median):

| | M1 | M2 |
|---|---|---|
| `op_ref_update` rc | 1.3%; 1.027 | 3.0%; 1.096 (in the PGO control 3.6%; 1.124) |
| `op_ref_update` off | 0.9%; 1.027 | 1.7%; 1.064 |
| `op_ref_pop` rc | 0.9%; 1.024 | 1.5%; 1.034 |
| `adaptive_churn` rc | 1.3%; 1.035 | 1.7%; 1.045 |
| `http_cycle_lexical` rc | 1.0%; 1.027 | 1.8%; 1.061 |
| `http_cycle_dynamic`, `dynamic_vec_phased` rc | 0.7%, 0.5% | 0.7%, 0.7% |
| `adaptive_fanout` rc | 2.8%; 1.116 | 1.1%; 1.020 |

The gain does not hang on it: the slowest placement of M2 takes 0.67 to 0.83 of the time of the *fastest* of M1. The reason was not looked for. It belongs to #517, which has the layout of the runtime.

## PGO, a limited control

bb07167, M1 and M2, each as `none` and as `pgo` with a temporary profile of its own that was **not committed**; `pgo.sh`, 21 placements x 3, five programs, none of them in the training set. It decides nothing about KEEP.

| rc | M2 / bb07167, `none` | M2 / bb07167, both `pgo` | M2 / M1, both `pgo` | M1 / bb07167, both `pgo` | `pgo` / `none`: bb07167, M1, M2 |
|---|---|---|---|---|---|
| `op_ref_update` | 0.560 | 0.416 (0.408-0.428) | 0.553 (0.535-0.572) | 0.753 | 0.868, 0.835, 0.646 |
| `op_ref_pop` | 0.574 | 0.461 (0.459-0.464) | 0.603 (0.596-0.609) | 0.764 | 0.784, 0.749, 0.630 |
| `adaptive_churn` | 0.626 | 0.540 (0.533-0.548) | 0.688 (0.678-0.698) | 0.785 | 0.853, 0.798, 0.736 |
| `http_cycle_dynamic` | 0.577 | 0.556 (0.554-0.558) | 0.761 (0.758-0.764) | 0.730 | 0.912, 0.882, 0.878 |
| `dynamic_vec_phased` | 0.611 | 0.597 (0.595-0.599) | 0.774 (0.771-0.776) | 0.772 | 0.913, 0.881, 0.892 |

- **M1 and M2 still gain with PGO, and the gains add up.** In the small programs M2 gains more with a profile than without.
- **PGO still works on the new runtime,** and does more for it than for the old one, except in `dynamic_vec_phased` against M1 (0.892, 0.881).
- **The spread** over placements is larger with a profile in `op_ref_update`: 6.6% for M1, 5.9% for M2 (bb07167 1.7%), the slowest of M1 1.298 of its median and of M2 1.213. In the others at most 2.8%. The random orders also undo the order PGO chose, so this is harsher than what a user gets.
- **What was linked** (`pgo-check.txt`): a compiler built with the temporary profile links, with `--layout=pgo --layout-strict`, exactly the archive that was measured, and as `none` exactly the measured M2.
- **A stale profile is refused.** The one in the repository belongs to an older runtime. With `--layout-strict` the build ends with exit 2, `profile STALE`, and writes neither a program nor a report. Without it there is a warning, the report says `effective = none`, and the ordinary archive is linked. `tests/layout.rs` and `tests/pgo_profile.rs`: 11 + 5 pass.
- **PGO NOT VALIDATED** for users: until #517 or #503 makes and commits a profile, `pgo` is off with this runtime.

## Behaviour

| check | result |
|---|---|
| runtime, ordinary and release | 422 + 15 pass in each |
| runtime with the ledger: lease audit, the `Full` oracle at every analysis, registry, diagnostics | 485 + 25 pass |
| programs through `bork build`: `trigger_safepoint`, `adaptive_publication`, `adaptive_refs`, `adaptive_analyses`, `adaptive_shapes`, `adaptive_timing`, `store_registration`, `debug_build`, and the corpus of `programs` in both runtimes, with `BORK_LEASE_AUDIT` and EAGER | 176 pass |
| the measured programs, M1 against M2, four policies (`repeat_decrement_phased` and `adaptive_fanout` not under tracing), three K/WORK: output and 10,512 totals of the collector at exit (`effects.py`). It compares numbers and not the sets; those the oracle checks | the same, but for one page of 4 KiB in two runs of `repeat_decrement_phased`; M1 alone varies between the same two values |
| exact numbers of hashes (`create_tests`, `membership_tests`, `table_tests`) | unchanged |
| the seeds and the collector (`the_seeds_of_the_maps_change_no_collection`): 50 random container programs of 120 steps, each with four first seeds, under `rc` and `rc-hybrid` | the same arenas gone after every step, the same generations settled. D was in another order in 141 of 150 comparisons, so the test does see the seeds. Every step agrees with the model, every collection with a `Full`, and the oracle left none out |
| mutations (`mutations.txt`) | 14 of 14 caught, among them a collector whose schedule, and one whose proofs, depend on the seed of a map |
| left to CI | goldens, `mir_*`, `parser`, `layout`, `executable_gate*`, the rest of the workspace |

**What stays as it is.** When the collector runs and what it reclaims: no decision of it reads a hash. The order inside one garbage set depended on a random seed before and does now; RFC 0008 promises none. No ABI, no field of `ArenaControl`, no default changed, no `unsafe`, no dependency.

**Replaying a test.** The order of the maps now depends on one number per thread. A failed test prints it, and with `BORK_TEST_MAP_SEED=<number>` it repeats. With one first seed the order of D and of the drops in a garbage set is the same again; with another both change (`the_same_seed_replays_a_run`). With SipHash that was not possible. The variable exists in test builds only.

## Not measured

The `paged` allocator, another processor, `rc-hybrid` with other K/WORK, PGO in other programs and policies. The hash does not withstand chosen keys, and need not: the runtime gives out the ids. The full campaign is #503.
