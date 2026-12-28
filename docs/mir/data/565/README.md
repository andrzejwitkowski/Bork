# #565: what a closure writes through a capture reaches the planner

Plan: [revision 2](https://github.com/andrzejwitkowski/Bork/issues/565#issuecomment-8125085747) and its
[supplement](https://github.com/andrzejwitkowski/Bork/issues/565#issuecomment-8125428199). Base `main` @ `0aa4edf`.
PR A is the planner (#587). PR B puts the environment of a written closure in the arena of the variable it is put into
(`build/expr.rs`, `codegen/llvm/lower.rs`), with a check of its own in `mir/verify.rs`; the mutations from number 31 on
are PR B's.

| file | |
|---|---|
| `base.tsv` | what the compiler of `0aa4edf` did with every program of `tests/fixtures/closure_writes`: release, and `-g` with the lease audit |
| `cases.tsv` | the programs of #565 as they are and with the arena of `n` made scoped again, for `../569/e0.rs` and for #533 |
| `mutate.py`, `mutations.txt` | each mutation breaks one rule and turns a named test red |
| `cost.rs`, `cost.sh`, `cost.txt` | the planner's time on the corpus and on generated programs, base against this PR; follow-up: #586 |

The programs, their exit codes and the placement matrix (why each object is program-lived or not) are in
`tests/closure_writes.rs` and `tests/fixtures/closure_writes`.

## What works that did not

Of the 98 programs of `base.tsv` (the first set; more were added with the mutations) the base gave the wanted exit for 44 (one fixture was corrected after the measurement:
`never_called` returns 0). Two of them are refused with and without a closure and stay refused
(`tests/fixtures/closure_writes_refused`: a `Ref` read back out of a counted object, a shape of #577).

## Where the implementation differs from the approved plan

- No `Passed` fact. `State` keeps which program-lived nodes really escape; a rule the body's own verification needs (a
  `Ref` handed to a named call or returned) marks a node program-lived without marking it escaping, and a closure literal
  replays only escapes. Named calls are followed exactly as before.
- What a body stores into an argument of its call is not replayed at the literal (the object lives with that argument, and
  the argument is judged where the call is made); only what comes from a capture leaves through it.
- A lease of the written variable is taken only when the variable is a handle (a reference or a callable): an object is
  built where its variable lives.
- `analyse_caps` no longer carries provenance into a local of plain data (as `Pass::add` already did not): an `i32` read
  out of an object and returned made the object program-lived.
- A captured value the analysis knows nothing at all about is replayed as holding something from outside; a written
  variable is judged more strictly (any call result is unknown).

In PR B:

- LLVM lowering changes (RFC 0009 had none): the environment of a closure carries the arena of a callable captured by
  address. The call ABI and the runtime are the same.
- `cb = mk(k)` was refused ("MIR lowering does not cover") and now runs; the plan allowed either.
- The fallback of `ref_homes` for a callable no assignment binds cannot be reached from source (mutation 34).
- PR A did not add the programs of the issue to `programs/build/closures` (plan, A5); PR B does.
- The verifier rule is wider than the plan's B4.2 (one literal): the builder makes a literal in a temporary first, so it
  follows whole-value copies and moves within one body, forward from the entry block, and keeps the homes of objects
  allocated in `home(x)` (several after a branch or a loop, each to be satisfied). A literal is judged where it is put. A
  value moved over from another captured variable is judged by what the variable still holds when the body returns:
  a rule that judged it at the move refused programs `ee347c5` runs (`overwritten_then_moved`,
  `moved_then_overwritten`).
- Two programs compiled on `ee347c5`, read freed memory under `-g`, and are now refused with an internal error:
  `a = { k }; b = move a` with both captured, when `b` still holds that environment as the body returns (also
  `closure_writes_refused/inner_to_outer`, where `a` is gone when `b` is called). Making them run needs the move to copy
  the environment into `b`'s arena (#583).
- The front end's object-lifetime check (`mir/escape.rs`) read `home(x)` as outliving every region, so naming the home in
  the builder let `t = Tk(move a)` past it. It now judges a literal's `home(x)` as the region of `x`'s local, which is what
  the builder named before: `bork check` answers as on `ee347c5` for every `.bork` file of the repository.
- Aliases through fields, results, parameters and containers, and how long an environment lives once it leaves the body,
  stay with #573.
- Two more `bork build` verdicts differ from `ee347c5`. A writing closure that moves a captured object into the closure
  it stores (`val o = N(5); val g = { -> cb = move (o) { -> o.id } }`), with `o` in a block or at the top level, built
  there and read freed memory under `-g`; it is now refused with the message `bork check` already gave on `ee347c5`. At
  the top level the program is valid and the refusal is imprecise (#589).
- Cost of the check (`verify_with` over all bodies, release, minimum of 15, two rounds, against `ee347c5`): a program of
  1601 bodies without closures within noise, the corpus (495 programs) +1.3 to +1.7 %, 400 writing closures +2.8 to +3.0 %.

## Known use after free that this work does not fix

Measured on `ee347c5` and on `2df1f66`, debug build with the lease audit; each is in the named issue with its program.

| shape | on both | owner |
|---|---|---|
| a closure moved by value: `cb = move (f) { -> f() }`, in a block or through a writing closure | invalid read | #583 |
| `b = move a`, `a` holding a capturing closure, `b` captured by address | invalid read; where both are captured by the writer, now refused with an internal error | #583 |
| an object, an object holding a closure or a `Vec` of the writing body, moved into the closure it stores in a captured variable | invalid read | #589 |

The last row is not #578 (no argument is involved) and not #583 (nothing forgets to copy: `handle_move_ok` answers that
the source outlives `home(x)`, because `outlives` reads it as the region of `x`'s parameter in this body).

Edited plans (`cases.tsv`, the `_scoped` rows, run with `../569/e0.rs` on `2df1f66`): only `s7_returns_scoped` is
refused. The criterion of #565 that asks the verifier to refuse them is moved to #533.

## The verifier rule is transitional

`EnvHomes` (`mir/verify.rs`) knows one body and whole values. The requirement on a program is that an environment
outlives every use through the variable it was put into; the rule asks for the variable's `home` itself, which is today's
placement policy, sufficient and stricter. A plan that merged arenas or chose a longer-lived one would be refused, never
wrongly accepted. #573 replaces the rule with a check of the lifetime relation and removes it.

The change adds no decision on the kind of a reference (`Ref`, `ArenaRef`, `AdapRef`) and nothing to adaptive tracking,
so it asks nothing of automatic classification, of removing `AdapRef` from the language or of proving tracking
unnecessary.

## A write through a closure makes no edge

A bare store into a variable adds a counted edge from what the variable held to what it gets, so `w = n` after `var w = k`
promotes `n` when `k` is program-lived. The same write inside a closure makes no edge (the lease is the variable's, not its
old target's), so `n` stays in its arena (`same_region_program_init`). Handing `w` to a call promotes `n` either way.

## Three older rules that promote from a set that is still empty (not changed here)

`add_ref_edges` (no source yet), `confine_as` (no owner object yet) and `ct_inc` in `analyse_caps` read an empty set as
"unknown" in an early round and promote for good. Direct code meets them; the new rules skip an empty set and are
judged again on the settled state. To look at after RFC 0009: #585.

`owner_known_called` keeps `n` in its arena, `owner_from_call_called` does not, and the difference is only where `t`
comes from. The same write without a closure promotes `n` even for `mk0()`; the closure of
`owner_from_call_not_called` does not. Two calls deeper (`owner_from_deep_call_not_called`) the instance is shared with
the callee's own (the depth cap of `clone_node`), whose return carries what the field captures.

## Cost

`cost.txt` (planner only, release, 7 rounds, one core). Gate: at most 5 % over the base.
The maintainer accepted the costs over it on 2026-12-27 (`read`, `write`, `nest`, as the numbers below say them); they are
not to be optimised before the refactoring, and are followed in #586. The whole `bork build` moves by at most 1.9 % on
the same programs (`compile.txt`).

- `corpus`, `plain`, `chain`: held, +0.9 to +4.9 %.
- `read` (closures that only read): **over**, +19.5 to +22 %. On 1600 functions (+7.9 ms): the static capture analysis
  2.9 ms, the pass that marks what is unknown 2.1 ms, the rest of the analysis of the settled state 0.9 ms, replaying the
  closure literals 0.6 ms, other per-body work about 1.4 ms. The rounds are the base's (2).
- `write`, `nest` (closures that write): +75 to +89 %, growing with the program as the base does. One round more than the
  base (3 against 2): what a closure body says reaches its maker in the second round and the third confirms it.

## Precision

Kept in their arena: a write between variables of one region, a captured value nothing writes, a closure that only reads,
a variable of an environment (`move` `FnMut`), an argument of a call. Program-lived: what a closure that may be called
later stores outward, also when it never is.
