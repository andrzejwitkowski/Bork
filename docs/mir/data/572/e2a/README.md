# #572 PR B (E2a of RFC 0009): certified fixpoint cost

Measured at `09e5df92` (release, `scripts/guarded.sh bench`, medians of 5 rounds, `base` / `new` / `base again` in turns) with the unchanged
scripts, inputs, and thresholds of `../measure.sh` and `../report.py`. Bases: merged E1 (`badb52e2`) and pre-E1 (`68c0531f`).

E2a gates: `verify` ≤ +5 % vs merged E1, full `bork build` ≤ +2.5 %, peak RSS ≤ +2 %; A/A > 2.5 % is `BLOCKED`.

## Against merged E1 (`badb52e2`)

Raw: `vs-e1-stage.tsv`, `vs-e1-build.tsv`.

### Stages (`cost.rs`)

| input | `verify` | `escape` | `plan` | peak RSS |
|---|---|---|---|---|
| `corpus0` | 144.03 → 103.71 ms (**−28.0 %**, A/A 0.1 %) | 12.16 → 12.29 ms (+1.1 %, A/A 1.2 %) | 10.57 → 10.50 ms (−0.7 %, A/A 0.9 %) | 16780 → 17028 KB (+1.5 %, A/A 1.1 %) |
| `chain4000` | 290.64 → 250.45 ms (**−13.8 %**, A/A 0.5 %) | 15.89 → 15.89 ms (0.0 %, **A/A 8.9 % `BLOCKED`**) | 27106.10 → 25915.66 ms (−4.4 %, A/A 0.1 %) | 43384 → 43300 KB (−0.2 %, A/A 0.3 %) |
| `self1000` | 133.21 → 112.79 ms (**−15.3 %**, A/A 1.1 %) | 7.05 → 7.08 ms (+0.4 %, A/A 1.0 %) | 9.07 → 8.93 ms (−1.5 %, A/A 1.0 %) | 21232 → 21216 KB (−0.1 %, A/A 0.0 %) |

### Whole compilation (`bork build`)

| input | wall | cpu | peak RSS |
|---|---|---|---|
| `corpus0` | 8.63 → 9.42 s (**+9.2 %**, A/A 1.6 %, `over` — see note) | 8.15 → 9.07 s (**+11.3 %**, A/A 1.7 %, `over` — see note) | 74428 → 74144 KB (−0.4 %, A/A 0.2 %) |
| `chain4000` | 44.98 → 44.16 s (−1.8 %, A/A 0.8 %) | 44.96 → 44.15 s (−1.8 %, A/A 0.8 %) | 239228 → 240944 KB (+0.7 %, A/A 0.2 %) |
| `self1000` | 3.83 → 2.95 s (**−23.0 %**, A/A 1.0 %) | 3.82 → 2.94 s (**−23.0 %**, A/A 1.0 %) | 1430844 → 1440136 KB (+0.6 %, A/A 0.0 %) |

## Against pre-E1 (`68c0531f`, E1 debt check)

Raw: `vs-pre-e1-stage.tsv`, `vs-pre-e1-build.tsv`.

### Stages (`cost.rs`)

| input | `verify` | `escape` | `plan` | peak RSS |
|---|---|---|---|---|
| `corpus0` | 139.98 → 102.94 ms (**−26.5 %**, A/A 0.1 %) | 10.85 → 12.21 ms (**+12.5 %**, A/A 0.2 %, `over`) | 10.29 → 10.46 ms (+1.7 %, A/A 1.5 %) | 16888 → 17016 KB (+0.8 %, A/A 0.5 %) |
| `chain4000` | 276.93 → 250.44 ms (**−9.6 %**, A/A 1.3 %) | 13.21 → 16.36 ms (**+23.8 %**, A/A 1.1 %, `over`) | 26539.73 → 25763.70 ms (−2.9 %, A/A 0.1 %) | 43484 → 43464 KB (0.0 %, A/A 0.3 %) |
| `self1000` | 127.49 → 111.57 ms (**−12.5 %**, A/A 1.9 %) | 5.37 → 7.13 ms (**+32.8 %**, A/A 1.3 %, `over`) | 8.91 → 9.07 ms (+1.8 %, A/A 1.1 %) | 21144 → 21292 KB (+0.7 %, A/A 0.6 %) |

### Whole compilation (`bork build`)

| input | wall | cpu | peak RSS |
|---|---|---|---|
| `corpus0` | 8.81 → 9.31 s (**+5.7 %**, A/A 2.5 %, `over` — see note) | 8.34 → 8.85 s (**+6.1 %**, A/A 2.0 %, `over` — see note) | 74300 → 74408 KB (+0.1 %, A/A 0.0 %) |
| `chain4000` | 45.25 → 44.77 s (−1.1 %, A/A 2.0 %) | 45.24 → 44.75 s (−1.1 %, A/A 2.0 %) | 239460 → 241048 KB (+0.7 %, A/A 0.5 %) |
| `self1000` | 3.75 → 2.87 s (**−23.5 %**, A/A 0.0 %) | 3.74 → 2.87 s (**−23.3 %**, A/A 0.3 %) | 1431104 → 1440164 KB (+0.6 %, A/A 0.0 %) |

E1's `verify` debt (+3.1 % / +6.3 % / +7.1 % in `../README.md`) is fully repaid (now −26.5 % / −9.6 % / −12.5 % vs `68c0531f`).
E1's `escape` debt (+12.5 % / +23.8 % / +32.8 % vs `68c0531f`) is untouched by E2a and remains owed before RFC 0009 closes.

## Isolated solve vs certification (`verify`, median of 5)

Measured separately with `SKIP=plan` (`sol` is checkpoint `c4be1129`, single Conf/T1+SP pass and `Cow` edges, no C1/C2/C5; `new_no_c5` is `cost.rs` at `09e5df92`; `new_c5` calls `verify_program(bodies.clone(), tcx)`, so it also pays `bodies.clone()` which production `emit_module_from` avoids by moving `bodies`).

| input | E1 (`badb52e2`) | `sol` (`c4be1129`) | C1/C2 (`new_no_c5 − sol`) | C5 + clone (`new_c5 − new_no_c5`) | `new_c5` vs E1 |
|---|---|---|---|---|---|
| `corpus0` | 144.36 ms | 93.26 ms (0.646x) | +10.07 ms (103.33 ms) | +4.33 ms (107.66 ms) | **0.746x** (−36.70 ms) |
| `chain4000` | 288.90 ms | 236.35 ms (0.818x) | +15.15 ms (251.50 ms) | +19.80 ms (271.30 ms) | **0.939x** (−17.60 ms) |
| `self1000` | 133.26 ms | 104.02 ms (0.781x) | +10.08 ms (114.10 ms) | +3.73 ms (117.83 ms) | **0.884x** (−15.43 ms) |

## Notes on `self1000` and `corpus0` `bork build`

- **`self1000` (−23 % wall/cpu, +0.6 % RSS):** `inputs.py` gives `self1000.bork` a `main()` with 1,000 sequential calls (absent from `cost.rs`). `bork build --emit-mir` dropped from 2.49 s (413,369 minor page faults) to 1.56 s (398,526 minor page faults), and the emitted `self1000` executables are byte-identical (`5,529,312` bytes).
- **`corpus0` (+9.2 % vs E1 and +5.7 % vs pre-E1 in the full grouped runs, `new` slower in 10/10 rounds):** not reproduced when `corpus0` is measured directly against E1 without `chain4000`/`self1000`, interleaved, or without LLVM/`clang`:
  - `INPUTS=corpus0 ROUNDS=5` via `measure.sh` (`vs-e1-corpus0-repeat-*.tsv`): `wall_s` 8.99 → 9.02 s (1.003x, A/A 1.8%, `ok`), `cpu_s` 8.65 → 8.51 s (0.984x, A/A 1.2%, `ok`), `rss_kb` 74496 → 74348 KB (0.998x, A/A 0.1%, `ok`), `verify` 143.96 → 104.23 ms (0.724x, A/A 0.6%, `ok`).
  - Per-file ABBA alternation across all 83 `corpus0` files (n=3): sum of per-file `cpu_s` medians `8.390 → 8.400 s` (`1.001x`, 19 slower / 20 faster / 44 tie).
  - Earlier single-pass interleaved checks on the 83 files: `9.404 → 9.453 s` (+0.5 %) and `8.720 → 8.800 s` (+0.9 %).
  - `bork build --emit-mir` across `corpus0` (3 rounds): `user` `base` 0.74 / 0.50 / 0.57 s, `again` 0.55 / 0.58 / 0.65 s, `new` 0.47 / 0.46 / 0.53 s (`new` faster 3/3).
  - Total minor page faults across `corpus0` (`bork build`): `base` 1,076,759, `new` 1,076,756, `again` 1,077,542.
  - The raw `over` results in the two full grouped runs are preserved above unchanged; why `new` was consistently slower specifically in grouped `measure.sh` runs on this host (`powersave` governor, load ~1.2) is unexplained.
