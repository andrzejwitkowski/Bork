# #517 M0: audit of the build and separation of the effects

    RECOMMENDATION: PARTIAL CONTINUE. Waiting for the decision of the owner; no production code was written
    align, loops of the program, 64 B:  CONTINUE to M1
    align, functions of the program:    REJECT (locks in the slowest placement)
    align, runtime:                     REJECT (no effect)
    CGU=1 without PGO:                  REJECT as it is (`op_ref_update` off 1.048, 3% gate FAIL)
    PGO with CGU=1:                     CONTINUE to M2, with the open question of files that run slowly
    PGO with today's units:             REJECT in favour of the above (slower, less stable)
    LLD order: nothing gained in a first look. Own linker script: no need seen. BOLT: no clear speed on top of PGO, maybe steadier; M3 decides
    STABILITY OF THE RUNTIME: not solved by align or PGO

Shared desktop, one Zen 5, one measured process at a time. Another microarchitecture: `NOT_RUN`. Definitions fixed before measuring: `GATES.md`. All tables: `tables.md`. Hashes and tools: `MANIFEST.txt`.

## 1. The real pipeline

- `build.rs` compiles the runtime with plain `rustc --crate-type staticlib -C opt-level=2`, no LTO flag, no target CPU (baseline x86-64), the `rustc` cargo uses. Rebuilt by hand it is the same file to the byte, so M0 measured the shipped archive.
- That means 11 codegen units plus the thin LTO rustc runs between them by itself. Without that LTO (`-C lto=off`) the runtime is 26-28% slower. `codegen-units=1` changes both things at once.
- The program: `default<O3>`, then LLVM 23.1 codegen for the **host CPU**, PIC. One `.text` section for the whole program, functions and loops aligned to 16 bytes. The same source gave the same object and executable twice.
- The link: `clang` with GNU ld, no script, no `--gc-sections`. Its built-in script already groups `.text.unlikely.*` and `.text.hot.*`. A PGO runtime has both (49 hot and 326 unlikely sections), today's has only unlikely ones.
- Each runtime function has a section of its own. The runtime crate is about 130 KB of code; 795 KB of `.text` in a program are mostly the Rust standard library.
- rustc is not pinned: CI uses `stable`, there is no `rust-toolchain.toml`.

## 2. Where the variation comes from (`audit.txt`, 8 groups x 6 runs, max/min - 1 of the medians)

| source | `arena_baseline` | `sort_loop` | `adaptive_churn` rc |
|---|---|---|---|
| the same file, again | 1.6% | 4.0% | 1.0% |
| the same file, no ASLR | 2.8% | 4.1% | 0.7% |
| 8 copies with the same hash | 3.2% | 1.3% | 2.0% |
| program moved by 0-112 bytes | **19.0%** | **20.0%** | 2.0% |
| runtime functions in random order | **19.3%** | **19.4%** | 1.5% |
| a busy sibling thread | 40% slower | 38% slower | 58% slower |

Rebuilding gives the same bytes, so it is no source of its own. Copies differ by up to 32% in L1I misses in `adaptive_churn` and by 2% in time. Why copies differ at all was not studied (physical pages are the hypothesis).

## 3. Alignment

Time against today's program, 12 offsets (screening):

| variant | `arena_baseline` | spread | `sort_loop` | spread |
|---|---|---|---|---|
| today | 1 | 17.8% | 1 | 18.4% |
| functions 32 / 64 | 1.023 / **1.088** | 15.2% / 1.7% | 1.016 / **1.091** | 15.2% / 2.6% |
| loops 32 | 0.988 | 11.9% | 0.974 | 13.5% |
| **loops 64** | **0.925** | **0.7%** | **0.922** | **0.6%** |
| both 64 | 0.924 | 0.7% | 0.924 | 1.1% |

- Confirmed with 5 runs over 12 offsets in 10 cells: 0.925 (0.889-0.962) and 0.928 (0.895-0.964), spread 18% -> under 1%. The other 8 cells 0.990-1.005, all PASS; only 5 of them have other machine code. `op_ref_update` and the two generated programs keep theirs and are controls. Against the standard link at most 1.008 in any cell (one artifact).
- 32 bytes are not enough here. Aligning functions alone makes every build equally slow. All of the gain is in the loops.
- It does nothing for reference operations: the hot loop of `op_ref_update` is not aligned by LLVM at all (same object), nor any loop of the two generated programs.
- Size: +0 to +208 bytes per program; that is up to +36% of a tiny program's own code and at most 0.03% of the executable's `.text`.
- **No global LLVM option is needed.** `llvm.loop.align` metadata on the latches of the optimised module gives the same machine code as `-align-loops=64` in 9 of 9 programs (`loop_meta.py`). All latches of a loop need the same id.
- Runtime, screening over 8 orders: functions 32/64, loops 32/64 and both give 0.995-1.014 without less spread. Its spread is only 1-3% to begin with.

## 4. CGU and PGO (21 random function orders x 5 runs)

Aggregate over the 17 runtime cells, time against today:

| | without PGO | with PGO |
|---|---|---|
| today's units | 1 (A) | 0.893 (C) |
| CGU=1 | 0.966 (B) | **0.873 (D)** |

- **PGO on its own: 9.6% over CGU=1** and 10.7% over today's units; the gate was 3%. D against B is PASS in every runtime cell, 0.775-0.955. On top of PGO, CGU=1 adds 2.2%.
- D against A: 0.785-0.920 in every runtime cell, all PASS. As linked today: 0.884. The two generated programs also gain (0.786 and 0.812), because they poll the runtime.
- CGU=1 alone: 0.90 in `adaptive_churn`, but **1.048 (1.043-1.053) in `op_ref_update` off, FAIL**, with 7% fewer instructions.
- `arena_baseline` and `sort_loop` are UNRESOLVED for B, C and D here: they do not use the changed code, and their own loops move by 18%. This is the noise `align` removes.

The gains are slightly less than additive: (D/C)/(B/A) = 1.012. Without the two `adaptive_churn` cells, whose program resembles two of the training programs, D is still PASS everywhere.

**PGO does not stabilise, and some files are slow.** In a few of the measured files D is far slower than in the rest:

| cell | slowest file / median, D | the same, A | L1I misses of D, median -> slowest |
|---|---|---|---|
| `repeat_decrement_phased` | 1.25 | 1.02 | 2.9 M -> 21.3 M |
| `adaptive_churn` | 1.13 | 1.02 | 7.8 M -> 25.0 M |
| `op_ref_update` tracing | 1.11 | 1.03 | 5.4 M -> 25.4 M |

**It is the file, not the order of the functions.** Checked after the campaign (`copies.txt`): 8 fresh copies, same bytes, of the slowest file of each cell.

| cell | slow file, then | slow file, now | its 8 copies | copies of a median file |
|---|---|---|---|---|
| `repeat_decrement_phased` | 91.2 ms | 90.9 | 73.1-76.3 | 73.3-79.2 |
| `adaptive_churn` | 126.6 | 122.9 | 111.3-138.4 | 111.3-112.5 |
| `adaptive_churn_noalloc` | 116.1 | 109.5 | 108.7-110.5 | 108.7-126.1 |
| `op_ref_update` rc | 122.4 | 115.5 | 114.9-115.5 | 114.6-116.5 |

A copy of a slow file is usually fast, and a copy of a median file can be slow. A slow one has many more L1I misses. The experiment shows that identical copies differ in speed; it does not show why. Placement in physical memory is an **unconfirmed** hypothesis. M2 found that the speed of one and the same file changes when its pages are loaded again (`../m2`, section 3). So "layout" in the tables means *one order in one file*, and the two are not separated there.
It also happens without any shuffle: with GNU ld and only the program moved, the spread of D is 5.9% (`adaptive_churn`, A 1.9%), 8.8% (`noalloc`, A 3.0%) and 4.2% (`scc`, A 2.6%), and a plain LLD link of D ran `noalloc` at 1.004 of B with 14 M misses, that is, without any of the gain (`l_std` in `tables.md`).
The PGO archives are more prone to it: more than 5% over the median of the cell were 0 of 399 cell-file pairs with A, 1 with B, 26 with C and 9 with D (cells share files, so these are not independent).
Seen from today's runtime the damage is small: of 399 cell-file pairs D is more than 3% slower than the mean of A in 1 (`repeat_decrement_phased`, 1.11), C in 8, B in 26. In the mean D beats A in every runtime cell in all these experiments.

**Cost.** (`sizes.txt`, `rss.txt`, `pauses.txt`)

| | A | B | C | D |
|---|---|---|---|---|
| `.text` of a program | 794,836 | -3.1% | +9.6% | +6.9% |
| code of the runtime crate | 129,608 | 107,363 | 205,611 | 186,181 |
| compiling the archive | 1.0 s | 1.9 s | 1.1 s | 1.8 s |
| pause p99, `http_cycle_dynamic` | 254 us | 260 us | 239 us | 238 us |
| peak RSS, `adaptive_churn` | 2864 KB | 2888 | 3104 (+8%) | 3036 (+6%) |

RSS of larger programs is equal within 0.4%. **The +6% of `adaptive_churn` (172 KB) is over the proposed 5% limit** and needs an absolute tolerance or a decision. Training takes under 10 s. An additional archive is 22 MB on disk.

**What M2 has to deal with**
- `llvm-profdata` must match the LLVM of **rustc** (22, raw format 10). The LLVM 23 of Bork refuses the profile. LLVM 21 was used here.
- A staticlib has no profiler runtime: `libprofiler_builtins` and `-u __llvm_profile_runtime` have to be linked by hand.
- The same profile gives the same archive to the byte. Training again gives a slightly different profile and another archive (random hash seeds are the likely reason), so the profile itself has to be stored (77 KB; `profiles/`).
- `tracing` is quadratic in some training programs; their N was cut to 3000.
- No compiler warnings about the profile.

## 5. First look at LLD and BOLT (3 cells, 8 orders; the study is M3)

Profiles from the training programs only. Against CGU=1 without PGO, then against PGO:

| | `op_ref_update` | `adaptive_churn` | `noalloc` | max/min - 1 of the orders |
|---|---|---|---|---|
| B + LLD symbol order | 0.988 | 1.000 | 0.999 | 2.5-3.2% (B 2.3-3.1%) |
| B + BOLT | 0.981 | 0.981 | 0.980 | 1.2-3.1% |
| D + LLD symbol order / D | 1.011 | 1.018 | 0.988 | 1.8-10.9% (D 1.4-11.3%) |
| D + BOLT / D | 1.032 (1.028-1.035) | 0.994 | 0.992 | **0.7-3.5%** |

- The input of BOLT is a link with relocations (`+q`), so that is its fair control: D + BOLT is 1.004 (0.964-1.034), 0.986 and 0.997 of D+q. No clear gain in speed over PGO. The 1.032 is against D, whose 8 files in that cell happened to be even.
- None of the 24 files of D + BOLT was slow. As slowness belongs to the file and is rare, 24 files do not prove that BOLT prevents it. M3 has to measure copies.
- 0.1 s per program, needs `--emit-relocs`, and it strips debug information unless told otherwise. Correctness was checked only by the output of the programs.

## 6. Limits

- **A large program with many aligned loops was not measured**: none of the loops of the two generated programs is aligned. M1 needs one.
- Changed against `GATES.md`: the cells were shortened to about 0.1 s after a pilot run of A and B, before the campaign; `dynamic_vec_phased` tracing has N=1000. The copies of section 4 were added after the results were known.
- Only this Zen 5. 64 bytes may not be the best elsewhere.
- The order of functions is shuffled by LLD; users get GNU ld. The standard link was measured too, but it is one layout and has no interval.
- 11 runs in the confirmation were dropped because the sibling thread stayed busy in all 4 tries (2 standard, 2 offset, 7 order).
- `align,pgo` against today, 12 offsets: PASS in all 10 cells, 0.93 for the two loop programs. Against PGO alone it is UNRESOLVED in `op_ref_update`, `adaptive_churn` and `noalloc` (1.011, 1.024, 1.018). M2 has to settle it.
- `NOT_RUN`: front-end stalls (the event works alone, not measured), another CPU, `paged` allocator, #516 again, M4.
- iTLB misses were close to zero everywhere and explain nothing.
- Function names in the hot list are led by the hashing of `ArenaId`, which fits the hypothesis of plan section 17. Its share was not measured.

## 7. Decisions for the owner (all accepted on 2026-12-23; RSS gate: max(1 MiB, 5% of the base))

1. M1: `align` for the loops of the program only, through metadata?
2. M2: PGO with CGU=1, although it does not stabilise the runtime?
3. Peak RSS +172 KB in `adaptive_churn`: accept an absolute tolerance, for example 1 MB?
4. #503: measure the archive of `build.rs`, which users get, instead of the one of `cargo build --release`? Recommended.

## Reproduce

`M=<work dir> archives.sh plain|gen|use`, `m0.py objects|aligned|train`, `audit.py`, `confirm.sh`, `m3_look.sh build|measure`, `table.py`. `shim-clang.sh.txt` goes to `$M/shim/clang`, rust-lld's `ld.lld` to `$M/lld/`, BOLT to `$M/tools/bolt`.
