# #517 M2: `--layout=pgo`

    PERFORMANCE: PASS. Aggregate of the runtime cells 0.876 of the ordinary archive, every runtime cell passes
    STABILITY: UNRESOLVED. More files run slowly than with the ordinary archive, and the slowest are far slower
    align,pgo: PASS against none in all 10 cells. NOT shown to be better than pgo alone: UNRESOLVED against it in `op_ref_update` rc and `adaptive_churn` rc
    MEMORY, BUILD TIME, SIZE: within the limits
    DECISION OF THE OWNER: KEEP as an option for speed, not as a cure for unstable runtimes. `default` stays `none`

One shared Zen 5. Gates were fixed before measuring: `GATES.md`. A = ordinary archive, P = PGO archive; hashes and the manifest of the profile: `MANIFEST.txt`. All rows: `tables.md`, `files.md`, `tail.md`.

## What it does

`build.rs` compiles a second archive with one codegen unit and the stored profile, if the manifest matches all of `rustc -vV`, every argument and the runtime sources exactly. `--layout=pgo` links it. The ordinary archive is the same file as before, to the byte.
States of the profile, tried through the real build: `profile-states.txt`. How to make it again: `crates/bork_runtime/pgo/README.md`.

## 1. Performance (21 function orders x 5 runs)

- P / A: aggregate 0.876; single runtime cells 0.792 (`op_ref_pop`) to 0.916 (`http_write_dynamic`), highest upper bound 0.928. The generated programs that poll the runtime: 0.780 and 0.815.
- `arena_baseline` and `sort_loop` do not use the changed code. With paired placements they are at 1.004 and 1.002, PASS.
- Pauses of the collector are 7-15% shorter at p50, p95 and p99 (`costs.txt`).

## 2. Stability (30 copies of one standard link, 8 cells)

| | slow files: over 5% above the median of the same archive | files over 3% slower than the median of **A** | worst file / median of **A** |
|---|---|---|---|
| A | 4 of 240, 1.7% (0.6-4.2%) | - | 1.09 |
| P | 15 of 240, 6.2% (3.8-10.1%) | 8 of 240, 3.3% (1.7-6.4%) | **1.39** (`adaptive_churn`) |

- **In the mean P is faster in every cell even with its slow files** (0.878-0.930, upper bounds up to 0.960), and 232 of 240 files are not slower than A by more than 3%.
- **The tail is the price.** One copy of `adaptive_churn` ran 1.61 times as long as the median copy, which is 39% slower than today's runtime. The slowest files have many more L1I misses (87 M against 8.5 M there). A user who gets such a file keeps it until its pages move.

## 3. The 9 slow cases of M0 (`files.md`)

The same files again, fresh copies, and the same file after its pages were dropped from the page cache:

- Of the 9 files, 5 now run within 3% of the usual time without anybody having touched them. The other 4 were still slow, one of them slower than before (138 ms, 122 in M0, usual 115).
- All 54 fresh copies ran within 5% of the usual time, 53 of them within 3%.
- **Dropping the pages of one file changes its speed, in both directions**: `op_ref_update` rc 115.0-135.3 ms, `adaptive_scc` 260-322 ms, with the same bytes at the same place on the disk.

So slowness belongs neither to the order of the functions nor to the file, but to something that changes when the file is loaded again. That fits the hypothesis that the physical placement of the pages decides. **It stays unconfirmed**: physical addresses were not read (that needs root), and the mechanism in the processor is unknown.

## 4. `align,pgo` (12 program offsets x 5 runs)

- Against `none`: PASS in all 10 cells, 0.782-0.938. The two loop programs keep the gain of `align` (0.938 and 0.932; spread 18% to under 3%), the others that of `pgo`.
- Against `pgo` alone: eight cells PASS. `op_ref_update` 0.995 (0.951-1.034) and `adaptive_churn` 1.006 (0.975-1.038) are UNRESOLVED, because of slow files on both sides. No cell is confirmed slower. So the combination is for programs with tight loops of their own, not a better `pgo`.

## 5. Memory (`memory.md`), gate max(1 MiB, 5%)

- P - A is -20 to +272 KB, from 1,000 to 300,000 arenas and from 1 to 64 threads with a domain each. It does not grow with either. PASS.
- Threads were measured with `off` only: the runtime allows the collector in one domain per process.
- A first version of the thread test was invalid, because its programs aborted for that reason. It was discarded; the test now checks the exit code.

## 6. Cost

- 1.9 s more in `build.rs`, about 6% of a clean release build of `bork` (36 s with 6 jobs), and only when the runtime or the profile changes. 22 MB more on disk.
- `.text` of a program +6.9%.
- **Every change of a runtime source file, even of a comment, turns `pgo` off** until `tools/pgo_runtime.sh` runs again (8 s). Nothing fails then: `bork build` says so, and `--layout-strict` refuses.

## 7. Repeatability

- Same profile: the same archive to the byte, in debug and release builds of `bork` and from another directory.
- Training again: another profile and another archive. The profile measured here is the one in the repository; the profile of M0 was another one and gave 0.873.
- Coverage: 258 functions, 131 of them never ran in training. No warning of the compiler about the profile.

## 8. Correctness

12 compiled test suites, the whole program corpus among them, pass when they link the PGO archive (`suites-on-pgo.txt`). Same exported functions, no counters in the archive. 7 of 7 mutations detected, and 3 of 3 of the qualification test (`mutations.txt`). The lease ledger exists only in the debug runtime, which PGO does not touch.
`tests/pgo_qualification.rs` proves that PGO is really used: it fails with an unusable profile, compares the program to the byte with one that names the archive itself, looks for hot sections, and compares five programs under four policies with ordinary builds. It is ignored in an ordinary `cargo test`; CI has a job for it.
The profile script writes to any directory, and a failed run leaves the old profile as it was (`profile-script.txt`).
The manifest got a second format after the measurements (whole toolchain, all arguments). Profile and archive are the measured ones, to the byte.
`NOT_RUN`: another processor, the `paged` allocator.
