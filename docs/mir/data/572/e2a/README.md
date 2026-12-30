# #572 PR B (E2a of RFC 0009): certified fixpoint cost

Main matrices (`vs-e1-*`, `vs-pre-e1-*`, `vs-e1-corpus0-repeat-*`) and isolated `verify` / `new_c5` numbers were measured at `09e5df92`
(release, `scripts/guarded.sh bench`, medians of 5 rounds, `base` / `new` / `base again` in turns) with unchanged `../measure.sh` and `../report.py`.
`vs-e1-corpus0-balanced-build.tsv` was measured on the final production code (post-`/simplify` cleanup) after the earlier `target/bench/` binaries
had been removed. Bases: merged E1 (`badb52e2`) and pre-E1 (`68c0531f`).

E2a gates: `verify` ≤ +5 % vs merged E1, full `bork build` ≤ +2.5 %, peak RSS ≤ +2 %; A/A > 2.5 % is `BLOCKED`.

## 1. Shared historical `verify` measurement without C5 (`cost.rs`)

`cost.rs` calls `Summaries::of` + `verify_executable_with`, which runs C1, C2, and C6 (and `Summaries::of_checked`) **without** `verify_program`'s C5 pass.

### Against merged E1 (`badb52e2`) — `vs-e1-stage.tsv`

| input | `verify` (no C5) | `escape` | `plan` | stage peak RSS |
|---|---|---|---|---|
| `corpus0` | 144.03 → 103.71 ms (−28.0 %, A/A 0.1 %) | 12.16 → 12.29 ms (+1.1 %, A/A 1.2 %) | 10.57 → 10.50 ms (−0.7 %, A/A 0.9 %) | 16780 → 17028 KB (+1.5 %, A/A 1.1 %) |
| `chain4000` | 290.64 → 250.45 ms (−13.8 %, A/A 0.5 %) | 15.89 → 15.89 ms (0.0 %, **A/A 8.9 % `BLOCKED`**) | 27106.10 → 25915.66 ms (−4.4 %, A/A 0.1 %) | 43384 → 43300 KB (−0.2 %, A/A 0.3 %) |
| `self1000` | 133.21 → 112.79 ms (−15.3 %, A/A 1.1 %) | 7.05 → 7.08 ms (+0.4 %, A/A 1.0 %) | 9.07 → 8.93 ms (−1.5 %, A/A 1.0 %) | 21232 → 21216 KB (−0.1 %, A/A 0.0 %) |

### Against pre-E1 (`68c0531f`) — `vs-pre-e1-stage.tsv`

| input | `verify` (no C5) | `escape` | `plan` | stage peak RSS |
|---|---|---|---|---|
| `corpus0` | 139.98 → 102.94 ms (−26.5 %, A/A 0.1 %) | 10.85 → 12.21 ms (**+12.5 %**, A/A 0.2 %, `over`) | 10.29 → 10.46 ms (+1.7 %, A/A 1.5 %) | 16888 → 17016 KB (+0.8 %, A/A 0.5 %) |
| `chain4000` | 276.93 → 250.44 ms (−9.6 %, A/A 1.3 %) | 13.21 → 16.36 ms (**+23.8 %**, A/A 1.1 %, `over`) | 26539.73 → 25763.70 ms (−2.9 %, A/A 0.1 %) | 43484 → 43464 KB (0.0 %, A/A 0.3 %) |
| `self1000` | 127.49 → 111.57 ms (−12.5 %, A/A 1.9 %) | 5.37 → 7.13 ms (**+32.8 %**, A/A 1.3 %, `over`) | 8.91 → 9.07 ms (+1.8 %, A/A 1.1 %) | 21144 → 21292 KB (+0.7 %, A/A 0.6 %) |

## 2. Full E2a certification (`verify_program`), C1/C2, and C5 + `bodies.clone()`

Measured separately at `09e5df92` with `SKIP=plan` (medians of 5; no separate TSV file was saved — exact sample lines recorded below):
- `sol`: checkpoint `c4be1129` (single Conf/T1+SP pass + `Cow` edges, no C1/C2/C5).
- `new_no_c5`: `cost.rs` at `09e5df92` (without C5).
- `new_c5`: calls `verify_program(bodies.clone(), tcx)` — includes **both** full C1/C2/C5/C6 certification **and** benchmark-only `bodies.clone()`, which production `emit_module_from` avoids by moving `bodies`.

| input | E1 (`badb52e2`) | `sol` (`c4be1129`) | C1/C2 (`new_no_c5 − sol`) | C5 + `bodies.clone()` (`new_c5 − new_no_c5`) | full E2a (`new_c5`) vs E1 | cross-run estimate vs `68c0531f`* |
|---|---|---|---|---|---|---|
| `corpus0` | 144.36 ms | 93.26 ms (0.646x) | +10.07 ms (103.33 ms) | +4.33 ms (107.66 ms) | **0.746x (−25.4 %)** | ~0.769x (−23.1 %) |
| `chain4000` | 288.90 ms | 236.35 ms (0.818x) | +15.15 ms (251.50 ms) | +19.80 ms (271.30 ms) | **0.939x (−6.1 %)** | ~0.998x (−0.2 %) |
| `self1000` | 133.26 ms | 104.02 ms (0.781x) | +10.08 ms (114.10 ms) | +3.73 ms (117.83 ms) | **0.884x (−11.6 %)** | ~0.947x (−5.3 %) |

\* Cross-run estimate = E1/pre-E1 ratio from `../README.md` (`1.031`, `1.063`, `1.071`) × measured `new_c5`/E1 ratio above; `new_c5` was **not** run directly against `68c0531f`.
Raw samples (ms):
- `corpus0`: `e1=[146.02, 142.87, 143.38, 144.86, 144.36]`, `sol=[93.1, 92.46, 93.26, 93.48, 93.26]`, `new_no_c5=[103.33, 105.6, 103.06, 102.8, 103.51]`, `new_c5=[107.86, 108.61, 107.48, 106.9, 107.66]`
- `chain4000`: `e1=[289.6, 283.47, 295.79, 288.2, 288.9]`, `sol=[235.57, 235.98, 236.81, 237.79, 236.35]`, `new_no_c5=[251.5, 250.6, 251.75, 250.54, 252.64]`, `new_c5=[272.83, 271.3, 271.03, 268.21, 272.4]`
- `self1000`: `e1=[133.46, 132.62, 133.06, 133.26, 134.55]`, `sol=[167.56, 104.69, 102.74, 104.02, 103.43]`, `new_no_c5=[112.02, 114.1, 119.76, 111.53, 120.76]`, `new_c5=[118.1, 117.94, 117.48, 117.83, 116.36]`

**E1 debt settlement:** based on full E2a (`new_c5`), E2a beats merged E1 on all three inputs (−25.4 % / −6.1 % / −11.6 %, even while paying `bodies.clone()`); combining with E1's regression against `68c0531f` gives an **estimated** −23.1 % (`corpus0`), ~−0.2 % / parity (`chain4000`), and −5.3 % (`self1000`). E1's `escape` debt (+12.5 % / +23.8 % / +32.8 % vs `68c0531f`) is untouched by E2a and remains owed before RFC 0009 closes.

## 3. Full `bork build` and peak RSS

### Against merged E1 (`badb52e2`) — `vs-e1-build.tsv`

| input | wall | cpu | peak RSS |
|---|---|---|---|
| `corpus0` | 8.63 → 9.42 s (**+9.2 %**, A/A 1.6 %, `over`) | 8.15 → 9.07 s (**+11.3 %**, A/A 1.7 %, `over`) | 74428 → 74144 KB (−0.4 %, A/A 0.2 %) |
| `chain4000` | 44.98 → 44.16 s (−1.8 %, A/A 0.8 %) | 44.96 → 44.15 s (−1.8 %, A/A 0.8 %) | 239228 → 240944 KB (+0.7 %, A/A 0.2 %) |
| `self1000` | 3.83 → 2.95 s (**−23.0 %**, A/A 1.0 %) | 3.82 → 2.94 s (**−23.0 %**, A/A 1.0 %) | 1430844 → 1440136 KB (+0.6 %, A/A 0.0 %) |

### Against pre-E1 (`68c0531f`) — `vs-pre-e1-build.tsv`

| input | wall | cpu | peak RSS |
|---|---|---|---|
| `corpus0` | 8.81 → 9.31 s (**+5.7 %**, A/A 2.5 %, `over`) | 8.34 → 8.85 s (**+6.1 %**, A/A 2.0 %, `over`) | 74300 → 74408 KB (+0.1 %, A/A 0.0 %) |
| `chain4000` | 45.25 → 44.77 s (−1.1 %, A/A 2.0 %) | 45.24 → 44.75 s (−1.1 %, A/A 2.0 %) | 239460 → 241048 KB (+0.7 %, A/A 0.5 %) |
| `self1000` | 3.75 → 2.87 s (**−23.5 %**, A/A 0.0 %) | 3.74 → 2.87 s (**−23.3 %**, A/A 0.3 %) | 1431104 → 1440164 KB (+0.6 %, A/A 0.0 %) |

### `corpus0` `bork build` gate status: **`BLOCKED` (accepted exception on 2026-12-30)**

The maintainer accepted merging E2a despite the unresolved `corpus0` `bork build` gate — **as a conscious exception, not as a pass**.
`BLOCKED` and all raw measurements remain unchanged; `corpus0` and E1's `escape` debt must be measured again before RFC 0009 closes.

All earlier `over` rows are preserved above unchanged. Follow-up measurements with the same binaries (and one final balanced run on post-`/simplify` code) did not confirm a regression, but the final balanced run hit A/A > 2.5 %:
- `INPUTS=corpus0 ROUNDS=5` via `measure.sh` (`vs-e1-corpus0-repeat-*.tsv`, `09e5df92`): `wall_s` 8.99 → 9.02 s (`1.003x`, A/A 1.8 %, `ok`), `cpu_s` 8.65 → 8.51 s (`0.984x`, A/A 1.2 %, `ok`), `rss_kb` 74496 → 74348 KB (`0.998x`, A/A 0.1 %, `ok`), `verify` (no C5) 143.96 → 104.23 ms (`0.724x`, A/A 0.6 %, `ok`).
- Final controlled balanced/reversed 5-round run (`vs-e1-corpus0-balanced-build.tsv`, orders `again new base`, `base new again`, `new again base`, `again base new`, `base again new`, final production code): `wall_s` 9.47 → 8.89 s (`0.939x`, `again` 8.81 s, **A/A 7.0 % `BLOCKED`**), `cpu_s` 8.98 → 8.49 s (`0.945x`, `again` 8.35 s, **A/A 7.0 % `BLOCKED`**), `rss_kb` 74288 → 74268 KB (`1.000x`, `again` 74528 KB, A/A 0.3 %, `ok`).
- Per-file ABBA alternation (n=3, 83 `corpus0` files, `09e5df92`): sum of per-file `cpu_s` medians `8.390 → 8.400 s` (`1.001x`, 19 slower / 20 faster / 44 tie).
- Earlier single-pass interleaved checks (`09e5df92`): `9.404 → 9.453 s` (+0.5 %) and `8.720 → 8.800 s` (+0.9 %).
- `bork build --emit-mir` across `corpus0` (3 rounds, `09e5df92`): `user` `new` 0.47 / 0.46 / 0.53 s vs `base` 0.74 / 0.50 / 0.57 s and `again` 0.55 / 0.58 / 0.65 s (faster 3/3).
- Total minor page faults across `corpus0`: `base` 1,076,759, `new` 1,076,756, `again` 1,077,542.

### `self1000` `bork build` (−23 %)

`inputs.py` gives `self1000.bork` a `main()` with 1,000 sequential calls (absent from `cost.rs`). `bork build --emit-mir` dropped from 2.49 s (413,369 minor page faults) to 1.56 s (398,526 minor page faults), and emitted executables are byte-identical (`5,529,312` bytes).

## 4. Peak RSS summary

All stage and build RSS measurements across both bases and `vs-e1-corpus0-balanced-build.tsv` are between −0.4 % and +1.5 % (within the +2 % gate).
