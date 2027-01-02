# #630: the arena of a holder, made early, takes its closures' environments and what they captured

Plan: [V3](https://github.com/andrzejwitkowski/Bork/issues/630#issuecomment-8293390675). Base `0b2de200`. Gates are those of its section 13, fixed before any measurement.

Heavy commands run as `scripts/guarded.sh timeout N ..` (measurements: `scripts/guarded.sh bench ..`) in the root of a worktree, with
`LD_LIBRARY_PATH` set as in `AGENTS.md`.

| file | what it says | how it was made |
|---|---|---|
| `corpus.py`, `corpus-base.tsv.gz`, `corpus-head.tsv.gz` | exit code, SHA-256 of the executable MIR and first error line of every tracked `.bork` file and of the 162 sources of #573, base and head | `python3 docs/mir/data/630/corpus.py BORK OUT.tsv` |
| `e0.txt` | `../569/e0.rs` over cases `p`, `m`, `b`: base and head | `e0.rs` copied into `tests/` of each, `CASES=../569/cases-X.tsv` |
| `d9.txt` | `verify_573.py --mode both` and `matrix.py --mode both` | `../573/d9/` |
| `mutate.py`, `mutations.txt` | 41 mutants, each against one named test | `python3 docs/mir/data/630/mutate.py` |
| `scaling.txt` | the 15 shapes of `plan::together::tests` for N = 100, 1000, 10 000 | `cargo test --lib mir::plan::together -- --nocapture --test-threads=1` |
| `cost.tsv`, `cost.txt` | D11 | `../569/cost-build.sh`, `../569/cost.sh`, `../569/cost.py` |
| `m1.rs`, `m1.sh`, `m1.py`, `m1.tsv`, `m1.txt` | M1 (time) and M4 (peak RSS) | `m1.rs` into `tests/` of both, `cargo test --release --no-run --test m1`, `m1.sh OUT base=.. head=.. again=..`, `m1.py OUT` |
| `pass_cost.rs`, `pass_cost.sh`, `pass_cost.txt` | M2 and M3: the pass alone | `pass_cost.sh OUT` |
| `runtime.py`, `runtime.tsv`, `runtime.txt` | R1–R4 against `7872b524`, the last version that built these programs (`crates/` is the same) | `runtime.py REF_BORK HEAD_BORK OUT` |
| `runtime-run1-blocked.{txt,tsv}` | the first runtime run of this head, BLOCKED; `runtime.txt` is the one repeat | as `runtime.py` |
| `r2_pinned.py`, `runtime-r2-pinned.{txt,tsv}` | R2 once more, every timed program on one Zen 5 CPU, ordered by the maintainer | `scripts/guarded.sh bench timeout 1200 python3 -B docs/mir/data/630/r2_pinned.py target/630/runtime docs/mir/data/630`, on the executables `runtime.py` left |
| `runtime-identity.txt` | the measured head executables against those of `b788f462`'s compiler | see the file |
| `builds.txt` | SHA of every binary measured | `sha256sum` |
| `embedded-groups.txt` | which programs inside Rust tests get a group | temporary log, see the file |
| `e0.sh`, `bench-build.sh`, `bench.sh` | the jobs behind `e0.txt` and the measurements | see their headers |

`before-w3-fix/` holds the results of the head before the fix of W3 (a `while` condition under a result arena); `before-w7-fix/`
those of `b788f462`, before the fix of W7 across generic instances.

## Decisions against plan V3

**Accepted** by the maintainer after the reviews of `b788f462` and `9920cbe1`; no leave to recover further shapes.

1. **W3 also asks the CFG.** A `while` condition is lowered outside the region of its loop, so under a result arena a holder whose
   block is on a CFG cycle gets no group, whatever its region says.
2. **Programs beyond the 26 positions of section 12.1**, by the same conditions W1–W7 and with no exception: `p11_holder_with_concat`,
   `p27`, `p29`, `p30`, `p31`–`p33`, `p34`, `p35` (both orders of the two instances), `p37` (`h.cb` read and copied where the group
   holds no object), `p38` (a closure without captures stored over `h.cb`). The base refuses each.
3. **Partial groups**, in the reversed interleave and beside a holder of #604. Section 12.2 lists the former as "no group"; the
   algorithm of section 8 groups the holder built first. The arenas keep their order: a group opens early only across nothing that
   opens a foreign dynamic arena. Refused programs stay refused (`c_w6_*`); accepted ones keep their output (`p28`, `p36`), where an
   arena moved past another would turn a weak reference strong (`100` into `15`).
4. **W7 across generic instances** (below), and the **three equivalent mutants** 9b, 13a, C2 with their reasons in `mutations.txt`.

Two corrections of the implementation, within the contract of V3:

* **W7 across generic instances.** The closure fields of a class are those of every grouped instance of its definition, and a read
  counts where the field of the instance read is callable. Before, the instance met last decided (`c_w7_generic_instances_*`,
  `p35_*`): in one order of two constructs a program took a hidden backward lease.
* The programs beside #604 (`p20`, `p29`, `c_w6_a_holder_of_604_*`) had a result arena, where #604 moves nothing; they now run it.

## What was measured against what

The results are those of the code of `b93016d3`. Later commits change only tests and `docs/` (`git diff --stat b93016d3 HEAD -- src
crates Cargo.toml Cargo.lock build.rs` is empty), so `p37` and `p38`, added after, are not in `corpus-head.tsv.gz`. The one file made
earlier is `embedded-groups.txt`, which says when.

## R2 is not passed on this head

The last, controlled run is **BLOCKED** for 3 blocks: |A/A| 2.8 % against 2.5 %. BLOCKED is not PASS. Nothing more was measured.

| R2 run | 3 blocks head/ref | A/A | 7 blocks head/ref | A/A | verdict |
|---|---|---|---|---|---|
| head before the W3 fix (`before-w3-fix/`) | -0.4 % | -1.6 % | +4.4 % | -1.1 % | held, older code |
| head before the W7 fix (`before-w7-fix/`) | +1.1 % | -1.0 % | +1.3 % | +0.2 % | held, older code |
| `b93016d3`, first (`runtime-run1-blocked.txt`) | +1.4 % | +2.7 % | +0.8 % | -0.9 % | BLOCKED |
| `b93016d3`, repeat (`runtime.txt`) | +8.0 % | -0.3 % | +3.2 % | -2.0 % | FAIL |
| `b93016d3`, pinned to CPU 1 (`runtime-r2-pinned.txt`) | -0.4 % | -2.8 % | +1.8 % | +0.6 % | **BLOCKED** |

The pinned run used the executables of the repeat, CPU 1 (Zen 5), its SMT sibling 1.8 % busy and nothing else on CPU 1 that the
counters show, `powersave` with `balance_performance`, no system setting changed. CPU and limits were committed before it (`625ee930`
in the branch). Slow rounds of about 2.3–2.4 s against 2.0 s still occur in `ref`, `head` and `again`: one core did not remove them,
so the placement on unlike cores, suggested before, does not explain the noise alone. Its cause is not established.

The head executables measured are byte for byte those the compiler before the W7 fix produces (`runtime-identity.txt`). That is
evidence about the code, not a pass of the gate.

## Memory

`class_reserved_bytes` is 8192 against 4096 in `7872b524` for groups of 3–5 blocks. It is what the allocator's size classes of the
group arena reserve, not the memory of the process: RSS is the same. The gate R3 is that the counters do not grow with the number of
calls, and they do not; the comparison with the reference is a separate fact, accepted, with no change to the runtime or allocator.

R0 (a program without a group costs nothing): the executable MIR is identical to the base's for every file outside
`tests/fixtures/holder_placement` (`corpus-*.tsv.gz`).

The programs of the matrix and the controls are `tests/fixtures/holder_placement`; `tests/object_contents.rs` says which group each gets and
runs every one with a group in all five modes with a clean audit and no backward lease.
