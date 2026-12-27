# #570: provenance with too many ways absorbs every join

The plan is [revision 2](https://github.com/andrzejwitkowski/Bork/issues/570#issuecomment-8116588126) with its [supplement](https://github.com/andrzejwitkowski/Bork/issues/570#issuecomment-8116653317). Norm: RFC 0009 §2. Base: `2114f33`, whose `src/` is that of `6e9944c` (#569).

**The mistake.** More than eight ways of a pointer became *one ordinary way* that proves nothing, and the next join put ways beside it again. The state of a block went back, and the solver of the lease pass could go round for ever.

**It hangs the compiler on right programs.** #569 had it on a graph only. 24 of the 64 layouts of `p6_source.bork` (its six `if` one way or the other round) are never built by the base. `red.txt` has both red tests, `layouts.py` asks the programs.

**The change.** `Pv::Many { claims }` absorbs every join. It proves nothing to any reader. A copy of it, and what is made of it, is `Many` too, with the claims of all inputs. Only a new value with valid evidence of its own leaves it: a `Vec` copy into a known arena, a field with a proven owner, a new observation. An arena operand that proves nothing takes that evidence away, whoever the owner is, and a field without a proven current owner has none, nor has anything read further down than one field.

## What is proven and what is measured

Of `pv` alone, by algebra (`pv_tests.rs` asks the real `join_pv`, for values and for whole maps):

1. The join is associative, commutative and idempotent, so it is the least upper bound of an order. The longest way up has `MAX_ALTS + 2` = 10 steps: from no entry or from no way, over eight ways and `Many` without a claim, to `Many` with one.
2. So the entry of a local at a block grows at most 10 times after the block got its first state, in every order of the work, whatever the transfers do.
3. If the solver ends, the settled `pv` holds what every edge brings in. This needs transfers that give the same answer for the same state, not monotone ones. The deep read is monotone all the same: a holder that knows less gives a value that knows no more (`a_deep_read_is_monotone_and_ends_in_a_loop`, for every pair of 34 values). It changes no join and no value of the domain, so 1 and 2 are as they were.

Not proven: that the solver ends for a whole program. That needs the joins of the other parts of the state to grow as well. On the graph of P6 nothing but `pv` changes, which the test checks. For the rest there is only the measurement: no open edge in any part of the state, in 4921 inputs (4057 and 864) and 22 orders. Neither says anything about the transfers. Those have tests of their own and the comparison with the base below.

## Results

    corpus, search, flips and their runs, cases    the same answers, byte by byte
    frozen replay, 4057 inputs in 22 orders        16 open edges before, none now; the same verdicts and findings
    carriers that depend on the order (#572)       the same 96 rows, in g_T1, g_T2, g_Z1 and g_Z2; not touched here
    many.py, 864 inputs in 22 orders               612 lose their ways: open edges in all 612 before, in none now; the same verdicts (432 right plans accepted, 432 wrong ones refused)
    layouts.py matrix, the 64 programs             before: 24 TIMEOUT, 40 ACCEPTED_CORRECT; now: 64 ACCEPTED_CORRECT
    layouts.py walk, 64 whose loops run            before: 34 TIMEOUT, 30 ACCEPTED_CORRECT; now: 64 ACCEPTED_CORRECT
    P6 graph, 1616 runs in 202 orders              every one ends and holds every edge (release; a debug build, as in CI, takes 25 random orders of each layout and start, not 200)
    lockstep, 1.2 million random steps             19,147 of 20,000 sequences reach `Many`; 1894 answers are proven that the base does not prove, each with its own proof (T17 below); 0 not explained
    mutations                                      55 of 55 caught, each by the test that is there for it; 62 of 62 of the harness
    cost, gate 5%                                  +0.3 to +2.9%, two copies of the base differ by 0.4% at most

`results.txt` has the output, `mutations.txt` the tests that caught each mutation, `mutations-harness.txt` the same for the harness, `layouts-*.tsv` a row for every program, `t17.tsv.gz` the proof of every answer of T17, `cost.tsv` the times.

**The corpus says nothing about the new rules.** Of the 4057 inputs of the replay, which are the corpus, the search and the cases of #569, one reaches `Many`: `case:p6_source`, of `cases-p.tsv`. No program of the corpus does. What does is `many.py`, the lockstep comparison and the unit tests.

**The one class in which more is proven than before (T17).** A field with a proven owner is read through a holder that is `Many`. The value has one way, with the evidence of the field: its arena, the root that arena has now, no pin. The base could give it several that differ in the pins of the holder, and lost them all at a later join when there were more than eight.

That this is the reason is not read off a mark, but proven for every answer by taking the cause away and doing the same steps again:

1. the base *without its limit* proves the answer too, so the limit is why the base does not;
2. the new version, *with a proven field no way out of `Many`*, does not prove it, so that field is why it does.

An answer without both is not explained, and that is a STOP. What SP says is taken as it is: `sp` is 1 only if `sp_check` finds nothing at all, and whether the object is protected where it lives is an answer of its own. `t17.tsv.gz` has for each of them the step of the collapse and the step of the field. No program of any set shows the class.

An earlier version of the comparison followed values with a mark. That was no proof: with `sp_check` made silent about `Many` it excused 22,499 answers, 18,793 more than without that mistake. The same mistake, and nine others that prove too much, are detected by the comparison as it is now (`planted.sh`, in `results.txt`). Only a difference without a proof counts as that: a file that is not whole, a crash of the comparison or a refusal of the guard gives no result.

**24 programs are accepted now that had no answer before**: `TIMEOUT -> ACCEPTED_CORRECT`, the hang itself. No program goes from refused or crashed to accepted. `ACCEPTED_CORRECT` means: built with and without `-g`, and four runs, three of them under the lease audit (`off`, `tracing`, `rc-hybrid`), do what an oracle says that shares nothing with the compiler.

**The loop of `p6_source` does not run.** Its first condition is false, so the right exit code of the 64 programs says little about them. That is why there is `walk`: the same function and the same six `if`, with counted loops and conditions that change. 72 inputs take every branch both ways, and what is printed is compared with an interpreter in `layouts.py`.

**One planted mistake the lockstep comparison does not see**: leaving `Many` although an arena operand took the evidence away. The way that comes out proves nothing either, so it is no more than the base proves. The rule is there so that no ways gather again, and `a_known_owner_is_no_evidence_against_an_arena_operand` holds it.

## Beside the table of RFC 0009 §2

- What is read out of a field of a `Many` holder stays `Many` unless the field has a proven, unmarked owner in the current instance. So does a value made of a `Many` reference.
- That holds for a read of any depth. `x = q.p.child` through a `Many` holder `q` was an ordinary way at first, and the claims of `q` were lost, because `local_input` handed `derive` no holder for a place that leaves the arena of its holder (found in the review of #582). The input names the holder now (`Input::Unknown`), and `derive` asks it one thing: whether it was `Many` before the statement. Nothing else of the holder comes with a deep read: no way, no pin, no root, no owner, as before. A proven owner of the first field is no evidence for what lies further down.
- A copy of a reference onto itself (`x = clone x`) does not go through `ref_val_pairs`. It keeps `Many` as well.
- The claims of a `Many` object that names the arena of an operand (`Home`, `ObjectArena`) were lost on the way into `derive`. They are kept. Ordinary ways lose their mark there, as before.
- `CallFresh`: with a hidden arena named by a `Many` object the result is `Many`, which is stricter than the `Old(None)` of the table. The ordinary arguments of a call that says `Fresh` are not looked at, as before: that is the trust in `RetOrigin::Fresh`, #571.
- A binding of a `match` is the handle it was matched out of (`lower.rs` loads it), so out of a `Many` value it is `Many`. Out of ordinary unproven ways it still gets the arena of the region. Whether that is a hole was not examined.
- The experiments the RFC quotes (407 copies, 7 of 4 million states) are not available and are no evidence here.

## Reproducing

The scripts are those of this directory, also for the base, which has none: go into a clean worktree of the version to ask, and call them by their path there. Below `NEW` is this directory. All that is heavy runs as a job of `scripts/guarded.sh`.

```sh
export LD_LIBRARY_PATH=..                                   # see AGENTS.md
cd BASE_WORKTREE && $NEW/run.sh OUT/base                    # about 100 seconds; the same in a worktree of the new version, OUT/new
$NEW/compare.sh frozen OUT/base; $NEW/compare.sh OUT/base OUT/new

cd BASE_WORKTREE && $NEW/lockstep.sh OUT/lock-base          # the same in the other, OUT/lock-new
python3 $NEW/lockstep.py OUT/lock-base/random.txt OUT/lock-new/random.txt OUT/t17.tsv      # the third file gets the proofs; t17.tsv.gz is that one
python3 $NEW/test_lockstep.py OUT/lock-base OUT/lock-new    # the nine scenarios
cd NEW_DETACHED_WORKTREE && $NEW/planted.sh OUT/lock-base/random.txt OUT/planted.txt       # compilers with a mistake

python3 $NEW/layouts.py ask matrix BORK COMMIT OUT/base.tsv DIR                            # or walk; for both compilers, under the guard
python3 $NEW/layouts.py compare OUT/base.tsv OUT/new.tsv

python3 $NEW/mutate.py; python3 $NEW/mutate_harness.py      # in a worktree of the new version, under the guard
```

- The end of a script says what it is: 0 done, 1 `FAIL`, 75 `BLOCKED`. `lockstep.py` has a code for each outcome, 10 only for a difference without a proof. A verdict that differs is no failure of a run: that is what `compare.sh`, `lockstep.py` and `layouts.py compare` say.
- `run.sh`, `lockstep.sh`, `planted.sh` and `cost.sh build` change the worktree they run in and put it back. They own it from before they look whether it is clean until it is clean again (`worktree.sh`). A second one ends with 75 and has touched nothing.
- `run.sh` of #569 lost the exit codes of its jobs, and its replay left out 324 inputs without a word: they are refused by the front end, which is now a row.
- `test_run.sh`, and with `python3` `test_layouts.py`, `test_lockstep.py` and `test_worktree.py`, test the harness without a compiler.
