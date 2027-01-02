# #630: the arena of a holder, made early, takes its closures' environments and what they captured

Plan: [V3](https://github.com/andrzejwitkowski/Bork/issues/630#issuecomment-8293390675). Base `0b2de200`. Gates are those of its section 13, fixed before any measurement.

Heavy commands run as `scripts/guarded.sh timeout N ..` (measurements: `scripts/guarded.sh bench ..`) in the root of a worktree, with
`LD_LIBRARY_PATH` set as in `AGENTS.md`.

| file | what it says | how it was made |
|---|---|---|
| `corpus.py`, `corpus-base.tsv.gz`, `corpus-head.tsv.gz` | exit code, SHA-256 of the executable MIR and first error line of every tracked `.bork` file and of the 162 sources of #573, base and head | `python3 docs/mir/data/630/corpus.py BORK OUT.tsv` |
| `e0.txt` | `../569/e0.rs` over cases `p`, `m`, `b`: base and head | `e0.rs` copied into `tests/` of each, `CASES=../569/cases-X.tsv` |
| `d9.txt` | `verify_573.py --mode both` and `matrix.py --mode both` | `../573/d9/` |
| `mutate.py`, `mutations.txt` | 38 mutants, each against one named test | `python3 docs/mir/data/630/mutate.py` |
| `scaling.txt` | the 14 shapes of `plan::together::tests` for N = 100, 1000, 10 000 | `cargo test --lib mir::plan::together -- --nocapture --test-threads=1` |
| `cost.tsv`, `cost.txt` | D11 | `../569/cost-build.sh`, `../569/cost.sh`, `../569/cost.py` |
| `m1.rs`, `m1.sh`, `m1.py`, `m1.tsv`, `m1.txt` | M1 (time) and M4 (peak RSS) | `m1.rs` into `tests/` of both, `cargo test --release --no-run --test m1`, `m1.sh OUT base=.. head=.. again=..`, `m1.py OUT` |
| `pass_cost.rs`, `pass_cost.sh`, `pass_cost.txt` | M2 and M3: the pass alone | `pass_cost.sh OUT` |
| `runtime.py`, `runtime.tsv`, `runtime.txt` | R1–R4 against `7872b524`, the last version that built these programs (`crates/` is the same) | `runtime.py REF_BORK HEAD_BORK OUT` |
| `builds.txt` | SHA of every binary measured | `sha256sum` |

| `embedded-groups.txt` | which programs inside Rust tests get a group | temporary log, see the file |
| `e0.sh`, `bench-build.sh`, `bench.sh` | the jobs behind `e0.txt` and the measurements | see their headers |

The results name the head they were made at. Commits after `66c2da45` add tests, and work counters that compile to nothing outside
tests; `scaling.txt` is that of the later head.

`before-w3-fix/` holds the results of the head before the fix of W3 (a `while` condition under a result arena) and of W7; the files here
are those of the head after it.

R0 (a program without a group costs nothing): the executable MIR is identical to the base's for every file outside
`tests/fixtures/holder_placement` (`corpus-*.tsv.gz`).

The programs of the matrix and the controls are `tests/fixtures/holder_placement`; `tests/object_contents.rs` says which group each gets and
runs every one with a group in all five modes with a clean audit and no backward lease.
