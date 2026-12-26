# #569 (E0 of RFC 0009): baseline, P1–P7, and what the comparison of R3 and K has to show

The plan is [revision 3](https://github.com/andrzejwitkowski/Bork/issues/569#issuecomment-8102742387). Everything here is about `6e9944c`, before #570 and #565. Nothing in `src/` changes.

    P1-P3    CONFIRMED: valid-looking programs read freed memory. One cause, #578
    P4       CONFIRMED on an edited plan: the reverse direction, for #533
    P5       REFUTED in its predicted effect, 7 shapes
    P6       CONFIRMED on the functions of the compiler: a cycle of 101 visits from visit 886, 25 blocks. #570
    P7       CONFIRMED: the planner says `Fresh` of a result that holds an argument, and with that a wrong plan is accepted. #571
    G        T1, T2, Z1 and Z2 answer as RFC §14 expects
    BLOCKED  the comparison with the original experiments: the two archives are not available here

## Reproducing

`run.sh base OUT` in a clean worktree of the base (`MANIFEST.txt`) builds the compiler and the tools and asks everything, as one job of `scripts/guarded.sh`, in about 30 seconds. Two runs give the same files, byte by byte.

| file | |
|---|---|
| `programs/`, `cases-p.tsv`, `cases-m.tsv` | the programs, and the questions: as it is, or with a planted planner mistake (`e0.rs` lists the edits) |
| `run-1/verdicts-base.tsv` | name, program, edits, verdict, exit code of a right run, what the runs did, findings. Four runs: plain, then `-g` with the lease audit under `off`, `tracing` and `rc-hybrid`; `!` marks what the runtime objects to |
| `run-1/{corpus,search,flip,flip_run}-base.tsv.gz` | the 826 programs of the corpus (542 give MIR), the 1846 programs of `../530/search.py`, 444 free arenas of 554 programs made scoped (56 accepted: 47 run clean, 9 do not), and what those runs did |
| `bad-plans.mir.txt` | the executable MIR of the seven programs of #565 and of `loop_565` today: the wrong plans, for the time after #565 |
| `expected.tsv` | the verdicts of both variants, frozen before their code |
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

**P5. The same with `r = n` before the closure** (`p5*`). Expected by the draft of the RFC: an internal Conf error, because `analyse_caps` does not look at `RefOp::Store`. Actual: seven shapes build and run right (`ArenaRef`, `Ref`, a loop, `None` first, by value, in a field), and the wrong plan is refused at the call. MIR: right. `analyse_caps` does ignore the store, but the environment also gets the origins of all it captured from the analysis that knows no order (`Rvalue::Closure` in `plan.rs`), and those are published. **Refuted** for the predicted effect. *Effect:* P5 adds nothing to #565.

**P6. The solver does not end** (`p6-fixpoint.patch`, `p6.txt`). 16 nodes of structure, lowered to 25 blocks, with the `fixpoint`, `join`, `cap` and reference copy of the compiler. Expected: an end. Actual: from visit 886 the whole state and the queue come back every 101 visits; the production loop makes the same visits and is not done after 5000. **Confirmed.** *Effect:* #570 is mandatory; its test is here, red.

- The other seven layouts and starts end in first-in-first-out order after 488 to 753 visits, and all eight do in last-in-first-out order after 197 to 293. They are slow or quick, not endless; none reached the limit.
- **Ending is not being right.** In first-in-first-out order, the one of the compiler, five of those seven stop in a state that is no fixpoint: 1 to 4 edges bring in something the state behind them does not hold. In a random order it is 70 of 200. The reason is the same `cap`.
- The same shape as a Borkprogram (`p6_source`) has 29 blocks and ends. That does not refute the graph.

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
