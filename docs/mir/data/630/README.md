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
| `runtime-identity.txt` | the measured head executables against those of `b788f462`'s compiler | see the file |
| `builds.txt` | SHA of every binary measured | `sha256sum` |
| `embedded-groups.txt` | which programs inside Rust tests get a group | temporary log, see the file |
| `e0.sh`, `bench-build.sh`, `bench.sh` | the jobs behind `e0.txt` and the measurements | see their headers |

`before-w3-fix/` holds the results of the head before the fix of W3 (a `while` condition under a result arena); `before-w7-fix/`
those of `b788f462`, before the fix of W7 across generic instances.

## Decisions against plan V3

**Accepted** by the maintainer after the review of `b788f462`; no leave to recover further shapes.

1. **W3 also asks the CFG.** A `while` condition is lowered outside the region of its loop, so under a result arena a holder whose
   block is on a CFG cycle gets no group, whatever its region says.
2. **Programs beyond the 26 positions of section 12.1**, by the same conditions W1–W7 and with no exception: `p11_holder_with_concat`,
   `p27`, `p29`, `p30`, `p31`–`p33`, `p34`. The base refuses each.

**Verified, awaiting confirmation: partial groups.** Section 12.2 lists the reversed interleave as "no group"; the algorithm of
section 8 groups the holder built first and leaves the other, and so does a holder of #604 between two holders. The arenas keep their
order: a group opens early only across nothing that opens a foreign dynamic arena. Refused programs stay refused (`c_w6_*`); the
accepted ones keep their output (`p28`, `p36`), where an arena moved past another would turn a weak reference strong (`100` into `15`).

**Open for decision**: accepted by the head, refused by the base, not on the list.

* `p35_generic_instances_scalar_read_{first,last}`: two generic instances, a scalar read through one. `b788f462` accepted one of the
  two orders. Without the callable check of the W7 correction, that read would refuse every group of the class again.
* `p37`: `h.cb` read as a value where the group holds no object, and the copy escapes. V3 has W7 only for groups with an object.
* `p38`: a constant closure stored over `h.cb` after the construct.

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

3 blocks: the first run was BLOCKED (A/A +2.7 %, head/ref +1.4 %), the one repeat FAILED (head/ref +8.0 %, A/A -0.3 %; 7 blocks +3.2 %).
BLOCKED and FAIL are not PASS, and nothing was measured a third time; the maintainer decides (plan section 15, item 9).

What is known: the machine has 4 Zen5 and 8 Zen5c cores under the `powersave` governor and the program has one thread; slow rounds of
about 2.3 s against 2.05 s occur in `ref` and `again` too, and in the failing run 5 of 9 rounds of `head` were slow against 1 of 9 of
each other. The head executables measured are byte for byte those the compiler before the W7 fix produces (`runtime-identity.txt`),
and that code was measured at +1.1 % (3 blocks) and +1.3 % (7 blocks) in `before-w7-fix/`. This explains the number; it does not pass the gate.

## Memory

`class_reserved_bytes` is 8192 against 4096 in `7872b524` for groups of 3–5 blocks. It is what the allocator's size classes of the
group arena reserve, not the memory of the process: RSS is the same. The gate R3 is that the counters do not grow with the number of
calls, and they do not; the comparison with the reference is a separate fact, accepted, with no change to the runtime or allocator.

R0 (a program without a group costs nothing): the executable MIR is identical to the base's for every file outside
`tests/fixtures/holder_placement` (`corpus-*.tsv.gz`).

The programs of the matrix and the controls are `tests/fixtures/holder_placement`; `tests/object_contents.rs` says which group each gets and
runs every one with a group in all five modes with a clean audit and no backward lease.
