# D9 Experiments & Reproducible Matrix (`#573` PR 4/5)

- **Baseline commit:** `50badcd3` (`origin/main` after PR `#628`).
- **Cumulative perf baseline:** `09077342` (after PR `#620`).
- **Profile / guard:** `--profile ci --features codegen`, run via `scripts/guarded.sh`, `BORK_LEASE_AUDIT=1` under `-g`.
- **Issue comments:**
  - Measurements & gate report: `#573#issuecomment-8262175654`
  - Approved D9 resolution: `#573#issuecomment-8262247008`

## Contents

- `sources/` — reproducible Family A, B, and C matrix programs (+ `P5_p0_ref_BAD.bork`, `A00_mkh_ret.bork`, `B00_mkq_opt.bork`).
- `sources_573.json` & `sources_573.tsv` — the 162 extracted `#573` revision 2 programs (`141` distinct UAFs + `21` controls incl. `ef_in_t`, `union_ok`, and `3` recursion controls; `pr5:p0_ref` is in `sources/P5_p0_ref_BAD.bork`). The remaining 3 of the 144 UAFs named in plan rev 2 §9 are already committed directly in `tests/fixtures/closure_env_refused/` (`seg_push_issue.bork`, `seg_push_t_i32.bork`, `seg_push_t_n.bork`): `141 + 3 = 144` exact bijection (`leaf_ref_fn (2)`, `ref_h_cap_later2 (2)`, `wrap_mm (2)` correspond to `r2_leaf_ref_fn_2.bork`, `r2_ref_h_cap_later2_2.bork`, `r2_wrap_mm_2.bork`). Bundled as JSON (keeping `sources_573/r1_cb2.bork` standalone for `envs_tests.rs`) so the PR stays under CodeRabbit's 100-file review limit. Unpack with `python3 -c 'import json,pathlib; [pathlib.Path("sources_573",k).write_text(v) for k,v in json.load(open("sources_573.json")).items()]'`.
- `expected.tsv` — baseline runtime oracle on `50badcd3` and approved PR 4 expected verdict per case.
- `matrix.py` — strict runner verifying every case in `expected.tsv` (accepted cases exit 5 with a valid complete 13-key `BORK_LEASE_AUDIT=1` report under `-g`; refused cases exit 1 with the expected verifier/`#589` diagnostic and never accept signals, crashes, missing files, panics, or `internal error`).
- `verify_573.py` — validates all `144/144` UAFs (`141` from `sources_573.json` + `3` PR 1 fixtures) and all `21/21` controls using `matrix.py`'s strict validators.
- `d9_measurements.txt` — raw baseline/narrowing probe outputs and final D11 `cost.sh` numbers (populated during PR 4 benchmarking).

## Approved D9 decisions

1. **Family A — A2 (`may_extend`):** per-parameter arena-extension claim in `EnvContract`, `Unknown` = may extend, checked in C5/settle/rollback/monotonicity, preserving `env_outlives(source, fixed_root_region)`. Recovers `pr1_union_ok.bork`, `A01`, `A02`, `A03`, `A21`; keeps `A07`–`A11`, `A15`, `A16`, and `cb2` refused (`0/144` false recoveries). Remaining valid Family A shapes tracked in `#574`.
2. **Family B — B2 (`whole_ret`):** computed for active and inert bodies, `Unknown` = `false`, all reachable return paths required, runtime-accurate `CopyInto` propagation (excluding plain enums without `copy_ref_enum_into`, keeping `B13`/`B14` refused). Recovers `B00_mkq_opt`, `B01`–`B03`, `B08`, `B09`, `B12`, `B15`, `B16`, `B18`. `B04`/`B05`/`B10` (already refused on `50badcd3`) must NOT silently turn accepted. `B06`/`B07`/`B17` tracked in `#574`.
3. **Family C — temporary refusal of `nocall` and `init_nocall`:** conservative `refills` kept; recovery (with `C03_viafn_BAD` / `C04_init_viafn_BAD` controls) tracked in `#575`.

Note: the prior session's private 532-case generator files are NOT in the repository and are NOT covered by blanket approval.

## Initial prototype measurements (`50badcd3`, `target/d9-work`)

- Corpus: 1,246 files, 778 built, 3,778 bodies (`848` active, `2,930` inert, `102` inert non-plain non-leaf non-callable return).
- Baseline `E2dGuard`: `144/144` UAFs refused; `1` corpus refusal (`tests/fixtures/closure_writes/pr1_union_ok.bork`); `ef_in_t.bork` `prod=0, e2d=0`; `ef_wr_t.bork` `prod=0, e2d=2`.
- Prototype `whole_ret` corpus cost (5-round median, before excluding plain enums): `Summaries::of_checked` `757.605 ms`; active-only `0.029 ms` (`0.004%`, `0` contracts changed); inert-only `0.271 ms` (`0.04%`, `64` contracts changed).
- Baseline sizes (`50badcd3`): `S=1664 B`, `Envs=56 B`, `EnvContract=96 B`, `BlockOut=352 B`.
