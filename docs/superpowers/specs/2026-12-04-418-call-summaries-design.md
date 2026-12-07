# #418 Phase 3: callee summaries for the placement planner

Status: approved (global least fixed point inside `converge`, no separate SCC pass). Implemented on `feat/387-adaptive-publication`, same PR as Phases 1, 2 and 4.

## Intent
`src/mir/plan.rs` has no callee knowledge. `escape_args` promotes every record passed to a call, and a call result is an *unresolved* seed in `promote_unknown`, which publishes every allocation of the target class. Summaries replace both with what the callee actually does, and keep today's behaviour wherever a summary is unavailable.

Goals: fewer unnecessary promotions with no loss of soundness. Non-goals: runtime or lowering changes, removing the adaptive executable gate, flow-sensitivity. Anti-goal: a summary that is cheaper than the fallback but can miss an escape (that is a use-after-free, not a perf bug).

## Summary contents (per `TermKind::Call` callee, per MIR body)
Over formals `P0..Pn` (args, hidden arena args excluded) and the result `R`:
- `escapes(Pi)`: what `Pi` points to may become program-lived, returned, or stored somewhere the body cannot name.
- `publishes(Pi)`: `Pi` flows into a value typed through adaptive `Ref<T>` (`AdaptivePublication`, RFC 0008 line 408).
- `flows(Pi -> R)`: the result may carry `Pi`'s origins (return provenance).
- `fresh(R)`: allocation sites (`NodeId`) the result may point to. These are global ids, so they map as they are.
- `stores(Pi -> Pj.field)`: `Pi`'s origins are stored into an object reachable from `Pj`.
- `owner(Pi)`: the lease owner constraint on `Pi`: one of `Region-local` (confined, no constraint on caller), `Pj` (leased by `Pj`'s arena), `Returned(sink)`, or `External`.
- `unknown`: explicit top flag: the body calls something without a summary, or does something the planner cannot model.

## Lattice and direction
- Order: set inclusion on each component; join is union; `bottom` = no effects, `top` = `unknown` set, which implies every component at its maximum.
- Height is finite: the components range over `n` params, `n^2` pairs, the sites of the program.
- **Direction: least fixed point from bottom.** Each body's summary is *derived from its analysed body* with the callee summaries it reads, so every fact is added because something in the body produced it. Starting at top and only adding facts cannot recover precision, so we do not start there. Unsoundness is prevented differently: any call with no summary (indirect `CallClosure`, a callee outside the program, a body the planner skips) contributes `unknown` at *that call site*, and `unknown` is absorbing under join.
- Transfer functions are monotone (they only read summaries and add facts), so iteration terminates and the result is the least solution.
- **Recursion / SCCs**: the existing `converge` loop already iterates all bodies to a global fixed point on a shared monotone `State`, so summaries live in `State` (`summaries: HashMap<callee, Summary>`, counted in `State::size`). A recursive call reads the current approximation, initially bottom. The result is the least fixed point of the SCC. We do not add a separate SCC pass in the first version (ordering would only save iterations).
- Soundness of reading a partial summary mid-iteration: every consumer effect (promotions, edges) is also monotone and irreversible, and the loop runs until nothing grows, so the final state equals the one computed from final summaries. This must be tested with the existing `plan_does_not_depend_on_body_order`.

## Use at a call
- `escape_args` becomes: for each arg, apply `escapes(Pi)`/`publishes(Pi)` instead of promoting. With no summary: today's rule.
- Call result origins = `fresh(R)` plus, for each `flows(Pi -> R)`, `origins(Pi)`. The result is *unresolved* (old behaviour) only if `unknown`.
- `stores(Pi -> Pj.field)` re-uses the existing `nested`/`field` facts; `owner(Pi)` feeds `confine` with the caller's owner for `Pj`.
- `vec_method` calls (`push`/`set`) keep their special case until their prelude bodies produce the same facts, then it can go.

## Approaches considered
1. **Global monotone `State` with summaries as facts (chosen).** Smallest change, reuses `converge`, sound by monotonicity.
2. Separate bottom-up SCC pass producing immutable summaries, then one planning pass. Cleaner interface, but duplicates the analysis, and the planner is flow-insensitive over a shared origin graph, so a body cannot be analysed in isolation.
3. Annotations on prelude functions. Does not cover user code, which is where the ~promotions are.

## Verification
- Planner-only tests with exact allocation-site assertions, each paired: a callee that keeps a parameter local (arg stays scoped) vs. one that stores it (promoted); a callee returning a fresh object vs. one returning its parameter; mutual recursion; an indirect call (falls back to today's result).
- Before/after of `tests/golden/memory_plan.txt` with every changed row classified, and the unchanged rows shown to be unchanged because of a fallback, not a bug.
- New executable programs under `programs/build/` run by `programs_corpus_lease_audit` with full report and `scoped_escape_attempts=0`. Adaptive-reference cases stay planner-only.

## Left to the builder
Exact `Summary` field types, how hidden arena args are indexed, and whether `vec_method` can be dropped in this PR.

## Open question for the owner
Is it acceptable that the first version has no separate SCC ordering (global fixed point only), or should the PR include an explicit SCC pass anyway?

## As built
- A summary is not a hand-written struct: it is the planner's own facts about **synthetic parameter origins** (`NodeId::synthetic`, `State.virt`), seeded before convergence (`seed_params`). Each carrying parameter has two: the object itself and its **contents** (`inner_of` / `deep`: what a read out of it yields; replayed as `reach` of the actual argument). Every body with a unique name starts at bottom, so an unfinished callee is never `Unknown`; only a callee without a body, a duplicate name or `CallClosure` falls back to `escape_args`.
- `State::facts` buckets, per body, every fact about that body's parameters **and fresh allocations**; `Pass::replay` substitutes the actual argument origins at each call site (parametric, no merging across sites).
- **Fresh return provenance.** A fresh allocation a callee returns is instantiated per call site (`clone_node`, depth capped at 2 as widening; `clones` map each instance back to its original and `converge` merges the two, so the plan of an allocation is its most demanding instance). The instance is placed in the caller's sink when the callee returned it (lowering allocates a returned construct in the result sink, which the neutral MIR does not show) and the call passes that sink; otherwise it is recorded in `via_call`.
- **The builder never hoists through a call.** `via_call` marks what reached a body through a call; if that body then returns it (`ret_in`) without it being placed in its sink, it is program-lived (checked each round in `converge`). This is what the corpus found for `return_hoisted_via_call`.
- **Logical lease-owner constraints.** A lease on a parameter owned by a caller arena or by another parameter's object is recorded (`Fact::Lease`, `LeaseOwner::{Sink, Param}`) and replayed with what the call passes for the callee's hidden arguments (`resolve` of the actual `ArenaTarget`) and the actual arguments, through the ordinary `confine`. An owner object this body places in a caller sink leases like that sink (`placed_in`). Phase 1's `Owner::Returned(Sink)` rule is the base case.
- **By-value copies** (`copied`): `copy_value_into` makes a new text, array, `Vec` or enum slot, so a copy refers to what the source referred to (`reach`), never to the source node. Used for closure captures, `CopyInto`/`Promote` and the `Ref`-argument rule. This replaced the first `rooted()` expansion.
- Kept conservative on purpose: a `Ref` argument leaving by a call stays program-lived (the verifier's `leaves_body` takes no callee summary and was **not** changed: it is a precision limit, not a soundness obligation); `Vec.push`/`set` of a ref or closure promotes what is pushed; plain data (`i32` read out of an object) carries no origins (`add` and `returned` check `carries`).
- Not done: nothing in the original obligation list. Adaptive executable lowering stays gated.

## Ownership across calls (found while testing #418)
A callee that moves one argument into another (`fun fill(h: &rw Holder, n: Node) { h.n = move n }`) crashed at runtime when the caller's `n` was block-local and `h` outlived it. The frontend rejected the same store written directly (`mir::escape`) and did not see it through a call; the baseline compiler (a684d9a) crashed identically. Promoting the allocation to Program does not fix it (a program-lived arena is rooted at the allocation's own sink), so this is an ownership violation, not a P3 confinement one, and it is now rejected the same way as the direct store:
- `escape::stores_of` computes, per body, which arguments are stored into which others, directly, through calls and through closure creation (fixed point; a call is a store of its caller's arguments).
- `escape::check` applies the direct-store rule to those pairs at each call and closure creation (`check_fail/classes/call_stores_arg_*`, `closure_stores_capture_*`, `method_stores_arg_*`; controls in `build/calls/`).

## Verification record
- Placement changes against a684d9a: 106 rows less conservative, 6 more conservative (all sound, listed in the commit message of the review); every changed `programs/build` row is run by the corpus on the debug runtime with the lease audit. Of the 22 `programs/check` rows, 12 programs build and run with identical stdout and exit code on the baseline and the new compiler, and the other 3 (no `main`) were run with a `main` added: no use-after-free diagnostics, `scoped_escape_attempts=0`.
- 65 of the 90 changed build rows are in programs that acquire no counted lease; for them the evidence is the debug runtime's handle checks and identical output, not the lease counters. Programs the planner work is load-bearing for are pinned in `LEASE_BEARING` (tests/programs.rs): the audit fails if they stop acquiring leases.
- A lease whose owner is another parameter (`call_lease_owned_by_other_arg`) is pinned by the planner-level `lease_owner_param_*` tests; the runtime audit alone does not distinguish it (the program survives without the replayed owner).
- Depth cap 2: verdicts identical with the cap at 1, 2 and 9; without the instance-to-original merge two of the three `depth_cap_*` tests fail.
- Each copy path (Vec/text/array, enum slot, closure capture, `CopyInto`/`Promote`) has a test that fails when only that path's rule is removed.
