# #518 M1b: membership in D is read from the control

    KEEP proposed. Once the gate is open, `v in D` is the same as `control(v)` Alive and dynamic, so D is not looked up where the control is at hand
    TIME against the parent (with M1a): 0.86-0.98 in the eight `rc` cells with an open gate, 0.97-1.00 in the five others, all PASS
    PRICE: a `Full` takes 0.4% longer (1.004, 1.001-1.007). `arena_baseline`: UNRESOLVED (1.002, 0.955-1.049). PGO: NOT VALIDATED

Archive of `build.rs`, layout `none`, one Zen 5. Gates and method: `../m0/GATES.md`, unchanged; cells fixed in `campaign.sh` before the first run, except the program of `Full`s, the pauses of two more programs and the million arenas, added when a longer `Full` was seen. Data: `tables.md`, `*.jsonl.gz`, `MANIFEST.txt`.

## What changed

- **Events.** E1 and E2 give the policy the mode of the arena, as `on_create` already did, instead of having it looked up in D.
- **Analysis.** One lookup of a candidate says whether it is still in D and gives its control, and one lookup of a target does the same. Before, each took two. The two lists of controls became one. A `Full` looks an arena up right before it traces it, as before.
- **End of an arena.** A lexical arena no longer asks the policy to take it out of D, where it never was.
- One function reads membership: `policy::in_d`. D keeps its list and its index: a `Full` walks it, and removal needs the index.

The order of S, of the garbage and so of the drops is what it was: gone candidates are taken out in the same way. Checked once against the parent: the same sequence of garbage in all 5,040 orders of the batch of the test below.
Nothing may depend on it: the RFC gives the order between arenas no meaning (§9.7). What it promises, and what the tests assert, is the set, the same sequence with and without truncation (Corollary F3), every drop before any payload goes (D1), and the drops of one arena in one piece, last registered first.

## The equivalence, moment by moment

`members` is `None` until the gate opens. **That is what no control can tell**, so the test for it stays; under every policy an event before the gate is still rejected by it.

| moment | control | D | can anything ask in between? |
|---|---|---|---|
| creation, publication (`new_control`) | inserted Alive | joins just before, same borrow | no |
| retain, release above zero, weak leases | state and mode unchanged | unchanged | - |
| `rehome`, `store`, `move_ref` | as retain and release | unchanged | - |
| registration (`register_glue`) | mode read, entry pushed | unchanged; the policy is told in the next borrow | nothing but a hook of the tests |
| gate opens (`open_gate`) | unchanged | filled from all controls, same borrow | no |
| start of a collection (`take_work`, `collect`) | unchanged | unchanged; refused in a destruction | no |
| candidates that died since they were queued | Dead or gone | absent | equal |
| release to zero, end of a scope (`destroy_control`) | Destroying first | out in the next borrow | only the epoch hook runs |
| `destroy_set`, phases 0 and 1 | Destroying in phase 1 | out in phase 0 | nothing runs before phase 2 |
| drops (phase 2, `run_drops`) | Destroying | absent | equal; no analysis starts here |
| recycling, control kept by a weak lease, control freed | Dead, Dead, gone | absent | equal |
| `off` | as above | kept as above after the gate, asked by nobody | - |

The mode of an arena never changes after its creation.

## A broken D is still noticed

- **Debug runtime (and tests):** D is compared with the control at every event, at the end of every arena, lexical ones included, and as before, all of it at every analysis (`IncompleteSnapshot`, `StaleMember`) before anything is destroyed.
- `rejected_event_outside_d_counts_pressure_without_creating_generation` takes a live arena out of D by hand. All its assertions stay, but for another reason: the lookup in D used to reject the event in silence; now `check_member` stops it before the policy acts, and the test demands that report. Without the check, in the ordinary runtime, the policy accepts the event and queues the arena. The other tests that break D are unchanged.
- **Ordinary runtime:** a `Full` still refuses a member that is not Alive and dynamic. An event or an `Incremental` no longer sees such a D, because it does not read it. Neither was a promise of the ordinary runtime; it is the price of the lookup.

## Tests

| suite | result |
|---|---|
| runtime, ordinary and release | 407 + 15 pass in each |
| runtime with the ledger (audit, oracle, registry, diagnostics) | 471 + 25 pass |
| programs through `bork build`: `trigger_safepoint`, `adaptive_publication`, `adaptive_refs`, `adaptive_analyses`, `adaptive_shapes`, `adaptive_timing`, `store_registration`, `debug_build`, and the corpus of `programs`, in both runtimes, with `BORK_LEASE_AUDIT` and EAGER | 176 pass, 0 fail |
| left to CI | goldens, `mir_*`, `parser`, `layout`, `executable_gate*`, the rest of the workspace |
| mutations (`mutations.txt`) | 23 of 23 caught: 3 of performance, 20 of correctness |

New in `arena/membership_tests.rs`: D is a scan of the controls after every step of random programs under all four policies (free, scoped, lexical and dead arenas, rehome, move, weak leases, polls); the same from inside drop glue, for a chain, a scope and a collected cycle; D broken by hand as a live arena that is missing, a lexical, a dead and a dying one that are members; exact lookup counts of events and analyses.
**Controls and candidates in step.** Taking dead candidates out of the batch moves others into their places, and S grows behind them. One test goes through all 5,040 orders of four live candidates (counts of 1, 3, 3 and 4, one of them scoped) and three dead ones (two gone, one kept by a weak lease), whole and truncated, with up to four arenas found on the way: the same garbage, sizes and edges every time. A second one does it through a poll with a queue that events filled, and checks what is promised about the order. Alone, the first catches each of three ways to get the lists out of step.
In `trigger_tests.rs`: E2 of a lexical owner, the rejection that a program can reach.

## Result

| cell | hashes per iteration | time, 30 rounds | time, 21 placements |
|---|---|---|---|
| `op_ref_update` rc | 42 -> 35 | 0.935 (0.912-0.962) | 0.931 (0.917-0.947) |
| `adaptive_churn` rc | 95 -> 81 | 0.978 (0.950-1.007) | 0.954 (0.948-0.960) |
| `adaptive_churn_noalloc` rc | 106 -> 88 | 0.911 (0.891-0.931) | 0.928 (0.919-0.938) |
| `http_cycle_dynamic` rc | 18,778 -> 15,746 | 0.858 (0.827-0.888) | 0.877 (0.874-0.880) |
| `http_cycle_lexical` rc | 202 -> 170 | 0.926 (0.908-0.945) | - |
| `dynamic_vec_phased` rc | 34,639 -> 29,148 | 0.922 (0.891-0.961) | - |
| `repeat_decrement_phased` rc | 31 -> 26 | 0.930 (0.904-0.961) | - |
| `adaptive_fanout` rc | 90 -> 77 | 0.932 (0.906-0.962) | - |
| `op_ref_update` tracing | 30 -> 29 | 0.973 (0.946-1.003) | - |
| `op_ref_update` off | 26 -> 25 | 0.966 (0.940-0.992) | - |
| `op_ref_pop` rc | 83 -> 83 | 0.999 (0.986-1.016) | - |
| `adaptive_churn` off | 50 -> 49 | 0.994 (0.989-1.001) | - |
| `dynamic_vec_phased` tracing, 5,404 `Full` | - | 0.993 (0.969-1.019) | 1.004 (1.001-1.007) |

- **`Full` pays, a little.** It never asked D for membership, so it saves nothing, and the shared list of controls costs it 0.3% of instructions. A program of 5,404 of them runs at 1.004 (1.001-1.007).
- **How the code got here.** The first form looked up all controls of a `Full` in a pass of its own: 1,256 -> 1,287 ms for a million arenas. The second went back to one pass, but read the list twice per arena: 1.010 (1.007-1.014) in the program above. Both were dropped. Each form was measured over all cells once; the table is the only run of the final one.
  In the run of the second form `op_ref_update` tracing was UNRESOLVED (1.000, 0.967-1.035); in that of the final one it is PASS with an interval of the same width. It is a noisy cell, not a gain.
- `adaptive_churn` rc was UNRESOLVED for the M1b variant of M0 (1.012). That verdict stands for that variant; this code, on top of M1a, is PASS in both measurements.
- `repeat_decrement_phased`: the count is that of the stable loop alone, the time includes building 30,000 arenas; its instructions fell by 7%.
- **Pauses.** p50 of `http_cycle_dynamic` 208 -> 182 us and of `dynamic_vec_phased` 213 -> 187 us. The longest pause is the one `Full` of these programs. Medians over 60 copies with 3,000 arenas: 0.65 -> 0.66 and 0.64 -> 0.67 ms, and one copy took 3.26 ms; over 30 copies with 30,000: 11.26 -> 11.51 ms (q10-q90 10.57-12.27 and 10.74-12.49); with a million: 1,202 -> 1,206 ms (1,197-1,264 and 1,198-1,236).
- **A million live arenas, dead cycles of two:** p50 1.03 us in both, the whole program 4.35 -> 4.09 s, the same peak memory.
- Peak RSS from -804 to +104 KB.
- Not measured: the time of `rc-hybrid`, other K/WORK, the `paged` allocator, another processor. **`rc-hybrid` is a mandatory part of the final, targeted qualification of #518**; the full campaign is #503.
- Carried to #503 (`docs/mir/adaptive-benchmark.md`): the pause of a `Full` over a million arenas, 1.2 s before and after this change. It is an existing cost, not a regression of M1b. `arena_baseline` as well.
