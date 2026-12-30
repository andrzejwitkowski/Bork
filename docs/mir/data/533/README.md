# #533 (E2b): R3, both directions and HomeProof

Plan: [plan](https://github.com/andrzejwitkowski/Bork/issues/533#issuecomment-8216038678), [supplement](https://github.com/andrzejwitkowski/Bork/issues/533#issuecomment-8216362101), [end of planning](https://github.com/andrzejwitkowski/Bork/issues/533#issuecomment-8216468276).

## Step 0: what `main` says before the work (`2c862a1c`)

`base.tsv` is what `../569/e0.rs` says about `../569/cases-{p,m,b}.tsv` and `../565/cases.tsv`. The 1846 programs of `../530/search.py` answer as in `../569/run-1/search-base.tsv.gz`, every row.
`corpus.py` asks a compiler about every `.bork` file of `programs/` and `tests/fixtures/` (1174 files, 761 with MIR); two versions agree if its files are the same.

What differs from the frozen lists of the plan (its section 12):

- **`b_replaced` is refused already**, as it is, with the same finding as in E0 (`../569/run-1/verdicts-base.tsv`). The plan listed it among the right programs that #533 will refuse. So #533 costs 22 programs that work today and not 23: `d3`, `d5`, `d6`, `d7`, `b_vec`, `b_rebound` and 16 rows of the search.
- `b_cycle_scoped`, `b_source_after_scoped`, `b_one_path_scoped`, `b_one_path_further_scoped`, `b_closed_value_scoped` and `b_closed_source_scoped` are refused already too: they stay refused and are no new refusals.
- `loop_565_free` does not apply any more: since #565 the planner makes that arena free by itself.

Every other row is as the plan says.

## PR 1: the home of a capture by address

`Expose` names the variable whose home the lowering puts into the environment, under the condition `When::Homed`; `TyCtx::is_homed` answers it, for the lowering and for whoever asks later. No analysis reads it yet, so no verdict and no MIR changes. `mutate.py` breaks the rule in eight ways.

## PR 2: obligations lost outside by-address captures

Fixes #534 (`Rehome` to `home(t)`), keeps explicit `Lex`/scoped obligations after `frefs` poison in `tracked_targets` and `holder_ref_targets`, and judges each non-poisoned current `pv` path in `content_kept` (#604) using one-sided `older` invalidated in `close` and gated by `created` in `conf` and `counted_order`. The two earlier-instance cases of #604 remain unjudged in #574. `mutate_pr2.py` runs nine sequential mutations under `scripts/guarded.sh`.
