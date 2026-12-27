# #569 (E0 of RFC 0009): baseline, P1–P7, and what the comparison of R3 and K has to show

The plan is [revision 3](https://github.com/andrzejwitkowski/Bork/issues/569#issuecomment-8102742387). Everything here is about `6e9944c`, before #570 and #565. Nothing in `src/` changes.

The first part, up to "What PR B has to show", is PR A. The result of the comparison is in "R3 and K" at the end.

    P1-P3    CONFIRMED: valid-looking programs read freed memory. One cause, #578
    P4       CONFIRMED on an edited plan: the reverse direction, for #533
    P5       REFUTED in its predicted effect, 6 shapes
    P6       CONFIRMED on the functions of the compiler: a cycle of 101 visits from visit 886, 25 blocks. #570
    P7       CONFIRMED: the planner says `Fresh` of a result that holds an argument, and with that a wrong plan is accepted. #571
    G        T1, T2, Z1 and Z2 answer as RFC §14 expects
    BLOCKED  the comparison with the original experiments: the two archives are not available here
    K        NO-GO: right in everything it was asked, but 10 to 32% slower than R3 where closures share variables (gate: 5%), with more branches (20, R3 has 12)
    R3       holds every gate that could be measured; two reservations are for the maintainer, see "Decision"

## Reproducing

`run.sh base OUT` in a clean worktree of the base (`MANIFEST.txt`) builds the compiler and the tools and asks everything, as one job of `scripts/guarded.sh`, in about 30 seconds. Two runs give the same files, byte by byte.
`run.sh r3 OUT` and `run.sh k OUT` apply the patches in a clean worktree and ask the same, with the replay and the planted mistakes (about 100 seconds); `compare.py OUT r3 BASE_OUT` compares. This was done from the patches alone: every file was that of `run-1/`.
`run.sh common OUT` is the shared part alone, and answers as the base does, byte by byte. `cost-build.sh` and `cost.sh` measure the time.

| file | |
|---|---|
| `programs/`, `cases-p.tsv`, `cases-m.tsv` | the programs, and the questions: as it is, or with a planted planner mistake (`e0.rs` lists the edits) |
| `run-1/verdicts-base.tsv` | name, program, edits, verdict, exit code of a right run, what the runs did, findings. Four runs: plain, then `-g` with the lease audit under `off`, `tracing` and `rc-hybrid`; `!` marks what the runtime objects to |
| `run-1/{corpus,search,flip,flip_run}-base.tsv.gz` | the 826 programs of the corpus (542 give MIR), the 1846 programs of `../530/search.py`, 444 free arenas of 554 programs made scoped (56 accepted: 47 run clean, 9 do not), and what those runs did |
| `bad-plans.mir.txt` | the executable MIR of the seven programs of #565 and of `loop_565` today: the wrong plans, for the time after #565 |
| `expected.tsv` | the verdicts of both variants, frozen before their code |
| `common.patch`, `r3.patch`, `k.patch` | the prototypes: `6e9944c` + `common.patch` + exactly one of the others, which replace one file, `src/mir/lease/model.rs` |
| `cases-b.tsv`, `replay.rs`, `compare.py` | more programs for the variants, the frozen replay in 22 orders with the planted mistakes, the comparison with `expected.tsv` |
| `cost*`, `captures.txt`, `counters.*`, `branches.py` | time and memory, the work counted, the rule for branches |
| `run-1/` for the variants | `verdicts-*.tsv`, `replay.tsv.gz`, `diagnostics.tsv`, `mutations.txt`, `search-changed.tsv`, `counters.txt`, `cost.txt`, `branches.txt` |
| `p6-fixpoint.patch`, `p6.txt`, `p6model.py` | P6: the test for #570, what it prints, and the model of the plan |

The search and the flips are those of the plan of #533: 20 of 20 rows as frozen there.

## P1–P7

The compiler is built from `6e9944c` in all of them. "MIR" is what the verifier of the executable MIR says.

**P1. A callee wraps its argument and stores it** (`p1`). Expected: refused, `n` dies with its block. Actual: builds; with `-g` `invalid handle access .. UnusedInPool` under all three collectors, without it exit 7 by luck. MIR: accepted. **Confirmed.** Controls: the direct store and the wrap without a callee are refused, `n` at the top level runs.

**P2. The same through `mk(n)`** (`p2`). As P1; without `-g` exit 0 instead of 7. **Confirmed.**

**P3. A closure does `out = Box(n)`** (`p3`). As P1. Without the closure it is refused, so refusing is right, not promoting as in #565. **Confirmed.**

*Effect of P1–P3:* one issue, #578, before E1 and E2a. `escape::stores_of` follows an argument through copies of a whole local only; put into a new object it is lost.

**P4. The creator writes `r = n` after it made the closure that reads `r`** (`p4*`). Expected: with the arena of `n` made scoped, refused where the closure leaves the body. Actual: refused, but **masked**: only the write `r = n` itself is refused, because the verifier cannot name the owner `home(r)` (#577), and nothing is said at the call. With that owner written as `current`, which is the same arena here, the plan is **accepted** (`p4_none_scoped_owner`), and the same plan with the write before the closure is refused at the call (`p5_none_scoped_owner`). `rev_write*` is the variant the runtime sees: the closure hands on what the creator wrote (`scoped dynamic child outlived its parent`). **Confirmed.** The planner's own placement is right. *Effect:* #533, both variants must cover it.

Only handles get here: the type checker lets no closure read a variable by address that is not `Copy`, so there is no such program for objects or closures.

**P5. The same with `r = n` before the closure** (`p5*`). Expected by the draft of the RFC: an internal Conf error, because `analyse_caps` does not look at `RefOp::Store`. Actual: six shapes build and run right (`ArenaRef`, `Ref`, a loop, `None` first, by value, in a field), and the wrong plan is refused at the call. MIR: right. `analyse_caps` does ignore the store, but the environment also gets the origins of all it captured from the analysis that knows no order (`Rvalue::Closure` in `plan.rs`), and those are published. **Refuted** for the predicted effect. *Effect:* P5 adds nothing to #565.

**P6. The solver does not end** (`p6-fixpoint.patch`, `p6.txt`). 16 nodes of structure, lowered to 25 blocks, with the `fixpoint`, `join`, `cap` and reference copy of the compiler. Expected: an end. Actual: from visit 886 the whole state and the queue come back every 101 visits; the production loop makes the same visits and is not done after 5000. **Confirmed.** *Effect:* #570 is mandatory; its test is here, red.

- The other seven layouts and starts end in first-in-first-out order after 488 to 753 visits, and all eight do in last-in-first-out order after 197 to 293. They are slow or quick, not endless; none reached the limit.
- **Ending is not being right.** In first-in-first-out order, the one of the compiler, five of those seven stop in a state that is no fixpoint: 1 to 4 edges bring in something the state behind them does not hold. In a random order it is 70 of 200. The reason is the same `cap`.
- The same shape as a Bork program (`p6_source`) has 29 blocks and ends. That does not refute the graph.

**P7. A false `Fresh`** (`p7*`). `mk` returns an object into which a closure put its parameter. Expected: `Unknown`. Actual: the planner says `Fresh` (`run-1/origins-base.tsv`); without the closure it says `Unknown`. The program runs right. With the arena of the argument scoped in its block (`p7_block_scoped`), and the claim of the planner as it is, the verifier **accepts** and the run reads freed memory; with `Unknown` the same plan is refused by SP. **Confirmed.** *Effect:* #571, no issue of its own.

## The gate G (RFC §14)

`g.bork` is the fixture of the RFC in the syntax of today: fields on lines of their own, and `if (true)` for the block. The origins of all results are empty.

| plan | how | verdict | exit |
|---|---|---|---|
| T1, all apart | the plan of the planner | accepted | 0 |
| T2, `Node(2, ..)` with `Wrap` | no entry for that allocation | accepted | 0 |
| Z1, `Wrap` scoped in the block | its entry changed | refused, Conf | |
| Z2, `parent` with `Wrap` | the executable MIR edited | accepted | 1 |

All as expected, so the fixture stays.

## What PR B has to show

`expected.tsv` was written before any code of the prototypes. Differences to the text of the plan, found by measuring:

- **D4** is refused on the base already, at the write of the creator (#577). `d4_owner` names that owner and tells the variants apart: R3 should accept it, K should not.
- **`rev_adapt`, `rev_nested`**: a reference converted in a closure into a scoped arena is accepted in either order, on the base and in both variants. That is a documented limit (RFC 0008 §17.1: an unproven target only opens `adap_open`), not a new hole.
- **HomeProof**: the builder puts the object a closure writes into `h` in `home(h)`, also through a call (its sink is `home(h)`). So the side of the closure can be proven.
- **Plan B of the pair for #565** is the program as the planner makes it today (`loop_565`). It breaks a rule and runs right, so #565 has to come before #533.

Rules fixed here as well:

- *Branches:* `branches.py` on `r3.patch` and `k.patch`: arms of a `match`, `if`, `while`, `let .. else`, without tests and without `common.patch`.
- *Counters* for N = 100, 1000 and 10,000, `E` the edges between variables, `H` the height of the facts of one: N variables that do not touch each other: at most 2N growths and no edge; a chain and a cycle: at most `41 * E` steps along edges for R3 and `E * H` for K; one variable read in N blocks: at most `N * (1 + H)` visits; N calls of others and N closures without handles add nothing.
- *Time:* the median of `Summaries::of` and the verification. `corpus0`, `chain4000`, `self1000`: at most 5% over the base for both, and K at most 5% over R3. `shared41` and `captures`: K at most 5% over R3. Two runs of the base may differ by 2.5% at most, else BLOCKED.

## R3 and K

R3 keeps the facts of a variable a closure may write in the state of the block, and from then on they only grow. K keeps them in one cell per variable, outside of the states, opened where the address is given away and never closed. Everything else is in `common.patch`: the contracts of closures, every check, the reverse direction, the marks of replaced objects, the replay.

### Verdicts

Both variants answer all 67 frozen rows as expected, and the 29 added later (`cases-b.tsv`). The corpus, its MIR, the 444 flipped arenas and what they do when run are those of the base, byte by byte. Of the 1846 programs of the search exactly the 20 frozen ones change. Nothing is accepted that the base refuses. The nine flipped plans the base accepts and the runtime stops are those of #542 (8) and #543 (1).

- The seven programs of #565, #533 with a wrong plan, the reverse direction in both forms and plan B of the pair for #565 are refused by both. Plan A runs and gives 21.
- `d4_owner` tells them apart as foreseen: R3 accepts it, K refuses.
- **`home_closure_other`**: the closure puts the new object into its own region. The base **and R3** accept that and the run reads freed memory; K refuses, because HomeProof fails. Revision 3 leaves this out on purpose (its §7 and §15). The proof itself (`S::homed`) is in `common.patch` and does not depend on cells.
- `home_creator_beside`: K refuses a right plan, the price of the creator's half of HomeProof.

The existing tests of `mir::`, the executable gate, the safepoint gate and the closure captures pass under both. The one red test is P6, which is red on the base.

### The frozen replay

4057 inputs, each in 22 orders: first in first out as in the compiler, last in first out, and 20 random ones (seeds 569 to 588).

- **Neither variant breaks it.** What is found is found on the unmodified solver too: `pv` in one program, `p6_source`, in some orders, the one of the compiler among them. That is #570. No row of the matrix is touched by it, so no second base was needed.
- Verdicts are the same in all orders. The findings of the visits and of the settled state are the same (`diagnostics.tsv`: no difference of any class).
- It found a real mistake of the prototype of R3, a join of `pv` that was not idempotent. It is corrected as revision 3 describes it (one way with the weakest root).
- **Not as the plan asked:** the obligations in the settled states are *not* the same in all orders, on the base either. In the four plans of `g` the carrier of a reference read from a field differs in 12 of 21 orders, because `carriers_of` gives a known owner for one and "unknown" for the other, and neither contains the other. R3 and K do the same there. K does it in a fifth program (`ok_field`, 6 orders), only in the analysis that makes the contracts. No verdict depends on it. It matters for #572.

Every planted mistake that applies to a variant is caught (`mutations.txt`): 19 for K; 15 for R3, which has no readers of cells, no queue for them and no HomeProof.

Beyond the limit of eight targets (`e0_tests.rs` in `common.patch`): ten kinds of sets, three orders, `ArenaRef` and `Ref`. Both variants report at least what the set without a limit gives.

### Work and time

All bounds hold for N = 100, 1000 and 10,000 (`counters.txt`), but for one row that is **BLOCKED**: one variable read in 10,000 blocks does not fit into the 6 GiB of the guard, on the unmodified compiler either (#537).

| input | R3 to base | K to base | K to R3 | gate |
|---|---|---|---|---|
| `corpus0` | -3.5% | -2.3% | +1.2% | held |
| `chain4000` | +3.1% | +2.9% | -0.1% | held |
| `self1000` | +3.3% | +3.8% | +0.5% | held |
| `shared41` | (+41%) | (+55%) | **+9.7%** | K fails |
| `shared41`, chain | (+92%) | (+152%) | **+31.7%** | K fails |
| `captures` | (+13%) | (+33%) | **+17.5%** | K fails |

Two copies of the base differ by 0.9% at most. In brackets: reported, no gate, because the base does not do this work. Peak memory is the same to a megabyte or two.

This is the **second** measurement. In the first (`cost-first.tsv`) K failed the same way (+10.4, +31.8, +16.6%), and R3 failed as well, by a little: `chain4000` +6.1%, `self1000` +5.1%. Those inputs have no closure, so what cost there was `common.patch` and not a model: +2.7% of the instructions, the model of R3 +0.7%. The cause was cut for both (smaller structures, the instruments left out of all timed binaries, the base included), every question was asked again, and both were measured again.

K was made faster four times before that (no copies of whole states at a join, versions of the copies, readers taken up again in one pass, arenas marked as made again only in loops); it began at more than five times R3 on the chain. What is left is the second visit of the blocks that read a cell before it grew. `kmin` in `cost.txt` never makes it, which is wrong and as fast as K could be: +6.5% on `shared41`, -12.9% on the chain, +2.7% on `captures`. So a better knowledge of who reads what could win back a part and not all of it.

### Decision

By the table of the plan: **K is NO-GO.** It is right, and it fails the gate of time against R3 on all three inputs, and the condition of RFC §11 as well (fewer branches than R3: it has 20, R3 12).

**R3 holds every criterion that could be measured**, so the return to revision 3 is permitted, with the correction of the reverse direction, which is in `common.patch`. It is not taken here, because two things are not a plain PASS and the plan does not let them pass for one:

1. The row of 10,000 readers is BLOCKED, for every version alike (#537).
2. The obligations depend on the order of the work in four programs, as on the base.

**Decided by the maintainer on 2026-12-27** ([#570](https://github.com/andrzejwitkowski/Bork/issues/570#issuecomment-8116588126)): #533 follows R3, with the reverse direction and HomeProof. K stays NO-GO. The text around this paragraph is as it was measured and written before the decision.

If both are accepted, #533 follows revision 3. Two recommendations go with it: take HomeProof from `common.patch` too, since it closes a hole that R3 and the base have, and keep #565 before #533.

For the milestones after RFC 0009, both variants alike: the contracts name positions, callees and no region or arena of a body; the facts of a plan are computed anew for each plan (the pair for #565 shows it); keeping an object and taking part in the graph are not mixed. One answer is no: the narrowing of an unknown target still rests on the written type `Ref<T>` (RFC 0008 §17.1), as on the base.
