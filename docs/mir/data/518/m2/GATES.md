# #518, M2: written before its first timed run

**Archives**, as `build.rs` makes them, layout `none`:
- `A` bb07167. `M1` 91805a0. `M2` this change.
- `Dplain` and `D`: M1 through the rewriting script of M0, without and with the cheap hash. They show how much of a gain is the hash and how much is code that moved.
- M2 with the new hash in a part of the maps only (`steps.py`): `Mc` the controls; `Mm` D, the candidates and S, which are one type; `L` both of these, so all but `Memo::many` and `destroy_set::seen`.

**Comparisons.** `M2/M1` decides. `M2/A` is the whole of #518. `Dplain/M1`, `D/Dplain`, `M2/D` split hash and code. `Mc/M1` and `Mm/M1` are the two large groups alone, `L/Mm` and `L/Mc` the same groups on top of the other, `M2/L` what `many` and `seen` add in the end.

**Gates**, those of `../m0/GATES.md`, unchanged: upper bound <= 1.03 PASS, lower bound > 1.03 FAIL, else UNRESOLVED; the aggregate of ten families; peak RSS at most max(1 MiB, 5%) over M1. A cell FAILs if it FAILs on copies or on placements, `adaptive_fanout` by its placements alone.
- **M2 is KEEP** if the aggregate `M2/M1` is at most 0.97 with its upper bound, no cell of `M2/M1` or `M2/A` FAILs, and the tests of distribution, scalability, memory and seeds pass.
- **The controls, and D with the candidates and S,** each keep the new hash if alone they reach 0.97 with the upper bound in one placed cell or more and FAIL in none.
- **`many` and `seen`** are hardly touched by any program (0 and 2 of 81 hashes in `adaptive_churn`). `rare.c` exercises each alone. They keep the new hash if there the upper bound of `M2/L` is below 1 and no cell FAILs. The bar is lower than 3% because one kind of map is less code than two. One that misses it goes back to SipHash, and the owner is told.
  Asked as `M2/L` and over 21 placements since a quick look, 15 runs of one link each, before this file was finished: changed alone on top of SipHash, `seen` gained nothing (177 against 174 ns), while all maps together gained a third (115 ns). Alone on top of the old hash is not the state in which it would be used.
- `Dplain/M1` within 0.97-1.03 in every placed cell: the gain is the hash. Otherwise what is moved code is named.
- Scalability: the opening of the gate per arena at 1,258,000 against 9,830 arenas must not grow by more than for M1 plus 20%, and must not be slower than M1 at either.
- Seed: the spread that is due to the seed at most 1.5% (standard deviation, `../m0/seed.py`), slowest of 16 seeds at most 1.05 of the median, or it is reported as a finding.

**Cells.** Copies, 30 rounds, `A`, `M1`, `M2`: the 17 cells of the aggregate; `rc-hybrid` where it does other work than `rc` (`http_cycle_dynamic`, `http_cycle_lexical`, `dynamic_vec_phased`) and for `op_ref_pop`; `op_ref_update` and the 5,404 `Full`s under tracing; `adaptive_churn` and `http_cycle_dynamic` at 256/64 and 4096/16384.
Placements, 21 x 3 runs:
- with `A`, `M1`, `Dplain`, `D`, `M2`, `Mc`, `Mm`, `L`: `op_ref_update`, `op_ref_pop`, `adaptive_churn`, `http_cycle_dynamic`, `dynamic_vec_phased`, all `rc`;
- with `A`, `AB`, `M1`, `M2`: `op_ref_pop` rc-hybrid. The marginal cost of M1c there, `M1/AB`, is UNRESOLVED on copies (1.036, 1.002-1.069) and gets a second look. **Its verdict of the qualification of M1 stays UNRESOLVED**, whatever comes out here;
- with `A`, `M1`, `M2`: `op_ref_update` off, rc-hybrid; `adaptive_churn` rc-hybrid; `adaptive_churn_noalloc` rc, rc-hybrid; `http_cycle_dynamic` rc-hybrid; `http_cycle_lexical` rc; `adaptive_fanout` rc (the 5% between runs is no obstacle to an effect of 20%); the `Full`s.
- `arena_baseline` over 12 offsets x 3, `M1`, `M2`: it does run changed code. An UNRESOLVED is expected and stays.
Beside them: gate opening at 9,830, 100,000 and 1,258,000 arenas; a million live arenas; `rare.c` over 21 placements x 5; seeds; peak RSS and pauses.

**Budget** 30 minutes for the timed programs. What is not reached is NOT_RUN. Nothing is extended after a result is seen. The full campaign is #503.

**PGO control** (after the KEEP, apart from it): A, M1, M2, each `none` and `pgo` with a temporary profile of its own, not committed; the programs of the training are not those that are measured. No gate of KEEP depends on it; it says whether the gain survives in the archive users of `--layout=pgo` get. Until a profile is committed: PGO NOT VALIDATED.
