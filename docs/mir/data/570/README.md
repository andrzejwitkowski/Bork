# #570: provenance with too many ways absorbs every join

The plan is [revision 2](https://github.com/andrzejwitkowski/Bork/issues/570#issuecomment-8116588126) with its [supplement](https://github.com/andrzejwitkowski/Bork/issues/570#issuecomment-8116653317). Norm: RFC 0009 §2. Base: `2114f33`, whose `src/` is that of `6e9944c` (#569).

**The mistake.** More than eight ways of a pointer became *one ordinary way* that proves nothing, and the next join put ways beside it again. The state of a block went back, and the solver of the lease pass could go round for ever.

**It hangs the compiler on right programs.** #569 had it on a graph only. 24 of the 64 layouts of `p6_source.bork` (its six `if` one way or the other round) are never built by the base. `red.txt` has both red tests, `layouts.py` asks the programs.

**The change.** `Pv::Many { claims }` absorbs every join. It proves nothing to any reader. A copy of it, and what is made of it, is `Many` too, with the claims of all inputs. Only a new value with valid evidence of its own leaves it: a `Vec` copy into a known arena, a field with a proven owner, a new observation. An arena operand that proves nothing takes that evidence away, whoever the owner is, and a field without a proven current owner has none.

## What is proven and what is measured

Of `pv` alone, by algebra (`pv_tests.rs` asks the real `join_pv`, for values and for whole maps):

1. The join is associative, commutative and idempotent, so it is the least upper bound of an order. The longest way up has `MAX_ALTS + 2` = 10 steps: from no entry or from no way, over eight ways and `Many` without a claim, to `Many` with one.
2. So the entry of a local at a block grows at most 10 times after the block got its first state, in every order of the work, whatever the transfers do.
3. If the solver ends, the settled `pv` holds what every edge brings in. This needs transfers that give the same answer for the same state, not monotone ones.

Not proven: that the solver ends for a whole program. That needs the joins of the other parts of the state to grow as well. On the graph of P6 nothing but `pv` changes, which the test checks. For the rest there is only the measurement: no open edge in any part of the state, in 4921 inputs (4057 and 864) and 22 orders. Neither says anything about the transfers. Those have tests of their own and the comparison with the base below.

## Results

    corpus, search, flips and their runs, cases    the same answers, byte by byte
    frozen replay, 4057 inputs in 22 orders        16 open edges before, none now; the same verdicts and findings
    carriers that depend on the order (#572)       the same 96 rows, in g_T1, g_T2, g_Z1 and g_Z2; not touched here
    many.py, 864 inputs in 22 orders               612 lose their ways: open edges in all 612 before, in none now; the same verdicts (432 right plans accepted, 432 wrong ones refused)
    layouts.py matrix, the 64 programs             before: 24 TIMEOUT, 40 ACCEPTED_CORRECT; now: 64 ACCEPTED_CORRECT
    layouts.py walk, 64 whose loops run            before: 34 TIMEOUT, 30 ACCEPTED_CORRECT; now: 64 ACCEPTED_CORRECT
    P6 graph, 1616 runs in all orders              every one ends and holds every edge (release; a debug build, as in CI, takes 25 random orders of each layout and start, not 200)
    lockstep, 1.2 million random steps             19,359 of 20,000 sequences reach `Many`; 2504 answers are proven that the base does not prove, each with its own proof (T17 below); 0 not explained
    mutations                                      48 of 48 caught, each by the test that is there for it; 40 of 40 of the harness
    cost, gate 5%                                  +0.9 to +2.5%, two copies of the base differ by 1.1% at most

`results.txt` has the output, `mutations.txt` the tests that caught each mutation, `mutations-harness.txt` the same for the harness, `layouts-*.tsv` a row for every program, `t17.tsv.gz` the proof of every answer of T17, `cost.tsv` the times.

**The corpus says nothing about the new rules.** One of its 4057 inputs reaches `Many`. What does is `many.py`, the lockstep comparison and the unit tests.

**The one class in which more is proven than before (T17).** A field with a proven owner is read through a holder that is `Many`. The value has one way, with the evidence of the field: its arena, the root that arena has now, no pin. The base could give it several that differ in the pins of the holder, and lost them all at a later join when there were more than eight.

That this is the reason is not read off a mark, but proven for every answer by taking the cause away and doing the same steps again:

1. the base *without its limit* proves the answer too, so the limit is why the base does not;
2. the new version, *with a proven field no way out of `Many`*, does not prove it, so that field is why it does.

An answer without both is not explained, and that is a STOP. `t17.tsv.gz` has for each of them the step of the collapse and the step of the field. No program of any set shows the class.

An earlier version of the comparison followed values with a mark. That was no proof: with `sp_check` made silent about `Many` it excused 22,499 answers, 18,793 more than without that mistake. The same mistake, and eight others that prove too much, stop the comparison as it is now (`planted.sh`, in `results.txt`).

**24 programs are accepted now that had no answer before**: `TIMEOUT -> ACCEPTED_CORRECT`, the hang itself. No program goes from refused or crashed to accepted. `ACCEPTED_CORRECT` means: built with and without `-g`, and four runs, three of them under the lease audit (`off`, `tracing`, `rc-hybrid`), do what an oracle says that shares nothing with the compiler.

**The loop of `p6_source` does not run.** Its first condition is false, so the right exit code of the 64 programs says little about them. That is why there is `walk`: the same function and the same six `if`, with counted loops and conditions that change. 72 inputs take every branch both ways, and what is printed is compared with an interpreter in `layouts.py`.

**One planted mistake the lockstep comparison does not see**: leaving `Many` although an arena operand took the evidence away. The way that comes out proves nothing either, so it is no more than the base proves. The rule is there so that no ways gather again, and `a_known_owner_is_no_evidence_against_an_arena_operand` holds it.

## Beside the table of RFC 0009 §2

- What is read out of a field of a `Many` holder stays `Many` unless the field has a proven, unmarked owner in the current instance. So does a value made of a `Many` reference.
- A copy of a reference onto itself (`x = clone x`) does not go through `ref_val_pairs`. It keeps `Many` as well.
- The claims of a `Many` object that names the arena of an operand (`Home`, `ObjectArena`) were lost on the way into `derive`. They are kept. Ordinary ways lose their mark there, as before.
- `CallFresh`: with a hidden arena named by a `Many` object the result is `Many`, which is stricter than the `Old(None)` of the table. The ordinary arguments of a call that says `Fresh` are not looked at, as before: that is the trust in `RetOrigin::Fresh`, #571.
- A binding of a `match` is the handle it was matched out of (`lower.rs` loads it), so out of a `Many` value it is `Many`. Out of ordinary unproven ways it still gets the arena of the region. Whether that is a hole was not examined.
- The experiments the RFC quotes (407 copies, 7 of 4 million states) are not available and are no evidence here.

## Reproducing

All of it runs as jobs of `scripts/guarded.sh`. `D569` names `docs/mir/data/569` with the results of #580 if the worktree does not have them.

- `run.sh OUT` in a clean worktree of a version asks it everything (about 90 seconds): the corpus, the search, the flips and their runs, the cases of #569, the frozen replay, and `many.py`. `compare.sh frozen OUT` compares a run of the base with what #569 froze, `compare.sh BASE NEW` two versions.
- `lockstep.sh OUT` in both worktrees, then `lockstep.py BASE/random.txt NEW/random.txt`, `test_lockstep.py BASE NEW` for the nine scenarios, and `planted.sh` for compilers with a mistake.
- `layouts.py ask matrix|walk BORK COMMIT OUT.tsv DIR` for both compilers, then `layouts.py compare`. It asks two control programs first: a compiler that does not even start here gives no result (75), and no exit code alone counts as a refusal.
- `mutate.py`, `mutate_harness.py`, `cost.sh`.
- `test_run.sh`, `test_layouts.py` and `test_lockstep.py` test the harness. Of `run.sh`: a job that crashes, hangs, is refused by the guard, or leaves out a row, an order, an input or its last line never counts as done, nor do the files of an earlier run. `run.sh` of #569 lost the exit codes of its jobs, and its replay left out 324 inputs without a word: they are refused by the front end, which is now a row.

A run that is not complete is `FAIL` (1) or `BLOCKED` (75). A verdict that differs is neither: that is what `compare.sh` says.
