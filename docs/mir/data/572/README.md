# #572 PR A (E1 of RFC 0009): what the event dictionary costs

E1 had a gate: no stage more than 5 % slower than the base, with a second copy of the base within 2.5 % of the first, or there is no result
(`BLOCKED`). **The stage gate is not met. The maintainer accepted this on 2026-12-29 as a deviation of E1; no threshold of the project changes.**

Base `68c0531f`, measured at `b35887c6`, release, medians of five rounds (base, new, base again in turns), `scripts/guarded.sh bench`.
Raw: `stage.tsv`, `build.tsv`; table: `report.py .`.

## Stages

| input | verification | `escape` | planner |
|---|---|---|---|
| `corpus0` | +3.1 % (+4 ms) | **+10.6 %** (+1.2 ms) over | +2.1 % |
| `chain4000` | **+6.3 %** (+17 ms) over | +26.8 % (+3.5 ms) `BLOCKED` (A/A 3.1 %) | -0.5 % `BLOCKED` (A/A 6.3 %) |
| `self1000` | **+7.1 %** (+9 ms) over | **+37.6 %** (+2.0 ms) over | +4.9 % |

Peak RSS of these processes is unchanged (within 1 %).

## Whole compilation (`bork build`)

| input | base | new | peak RSS |
|---|---|---|---|
| `corpus0` | 9.76 s | 9.30 s | 73 MB, unchanged |
| `chain4000` | 44.54 s | 44.51 s | 235 MB, unchanged |
| `self1000` | 3.72 s | 3.71 s | 1.4 GB, unchanged |

A/A at most 1.5 %: no difference this measurement can tell. That `corpus0` came out 5 % faster has no explanation and is not counted as a gain.
The added stage times are of the order of 0.05 to 0.3 % of a compilation; `cost.rs` calls the analyses itself, so this share is an estimate.

## Where the time goes

A consumer used to match the instruction itself and do nothing for most variants. Now the dictionary builds every event and the consumer
classifies it; `escape` does so in every round of its fixed point. A callback called directly instead of through `dyn` took `escape` on
`chain4000` from about +48 % to about +27 %. The rest was not profiled. `STEPS` of #578 did not change (366 -> 716, 4284 -> 24354, 250 -> 470).

## Still owed

Measure again **after E2a** and **after #574 to #576**, with the same base, inputs and rules, and settle the regression before RFC 0009 closes.

```
git worktree add --detach <base> 68c0531f
# in <base>, with these scripts:   CARGO_TARGET_DIR=<dir-base> docs/mir/data/572/measure.sh build base <out>
# in the worktree of the change:   CARGO_TARGET_DIR=<dir-new>  docs/mir/data/572/measure.sh build new <out>
scripts/guarded.sh bench docs/mir/data/572/measure.sh run <out>     # about 45 minutes
python3 -I docs/mir/data/572/report.py <out>
```

`LD_LIBRARY_PATH` as in `AGENTS.md`. The base needs a copy of `docs/mir/data/572/` and `scripts/guarded.sh` if it has none.
