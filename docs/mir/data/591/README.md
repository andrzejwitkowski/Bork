# #591: a reference that leaves a block as its value

Plan: [revision 1](https://github.com/andrzejwitkowski/Bork/issues/591#issuecomment-8142961377),
[revision 2](https://github.com/andrzejwitkowski/Bork/issues/591#issuecomment-8143450161) and its
[resolution](https://github.com/andrzejwitkowski/Bork/issues/591#issuecomment-8143831140). Base `main` @ `4f1397e`.
PR A (#597) is the use after free: a handle read from a field of an object of the block, handed out by an `if` or a `when`. PR B is
the lost objects (`return`, `if val`, loops, `?:`), also those that PR A lost: the last section. Its plan:
[revision 1](https://github.com/andrzejwitkowski/Bork/issues/591#issuecomment-8148127706),
[revision 2](https://github.com/andrzejwitkowski/Bork/issues/591#issuecomment-8150322471). The sections in between are PR A as it was merged.

| file | |
|---|---|
| `base.tsv` | what the compiler before this PR did with every program of `tests/fixtures/block_values`: `-g`, `BORK_ADAPTIVE_GC=off`, lease audit. The binary was built from `cafc8d5`; up to `4f1397e` only the PGO manifest changed in `src` and `crates` |
| `programs.py`, `programs.tsv` | the compiler of `main` @ `bdea044` against this PR on 1536 generated programs; what each class means is at the head of the script |
| `observed.tsv` | the same script and compilers on 1368 programs that take a handle out of an observed object and out of the `if val`: a search for wrong refusals |
| `blocks.py`, `blocks.tsv` | PR B: 3624 programs with the value of a block and the same code without the block; `blocks.tsv` has how each ends with `main` and with this PR. Judged against ends that follow from the language, not from a compiler; `blocks.py --check blocks.tsv` judges the file again |
| `test_blocks.py` | what `blocks.py` takes for right, on made-up results |
| `mutate.py`, `mutations.txt` | each mutation breaks one rule and turns a named test red (the runner is that of `../565`) |

The programs are in `tests/fixtures/block_values`, each run for `ArenaRef` and for `Ref`, in release and with `-g` under every
collector. `tests/block_values.rs` also has the table of which of them get a transfer, and the verifier on edited MIR.

## What was wrong

A handle in a field has the kind of the arena its object is in. Read out of an object of the same arena it is `Arena` or `Borrow`
(RFC 0008 §5.2): no lease, good only as long as that arena. `if` and `when` put it into their result as it was, and the arena ended
with the block. The arm of an `if val` made a handle of its own already, which is why only the first two were affected. The verifier
accepted it: a handle read from an object of a scoped arena named that arena, and nothing asked what keeps the arena.

## What changed

- **Verifier** (`src/mir/lease/ends.rs`, `lease.rs`). For every reference and every object it records *whose end may end it*: an arena, the
  end owners of the strong root that keeps a dynamic arena, the observation the object was read under. These are obligations only. They
  have a type of their own, `End`, so that no rule which looks for a proof can take one for it. A join is the union, and a path that knows
  nothing adds the unknown obligation. An object read out of a field, a payload or an element is another object than its holder: its own
  proven owner counts, and without one the region of the variable it was reached from. When an observation ends, or its slot is taken again, what it kept is marked as gone and stays so.
- **Builder** (`src/mir/build/leave.rs`). The value of an `if` or a `when` that is read from an object of the block is handed out with one
  `Rehome`, made for the region the outermost block stands in, right before it goes into the result. `?:` picks its side first. Nothing is
  added when the object is from before the block, or is a literal built outside it; what a literal *holds* may be elsewhere.

A call takes part on both sides: the lease of its result has the obligations recorded for the result, and a function may not return a handle
that depends on one of its own regions or on an observation of its own (the caller takes the result for one made in an arena it gave).

## What may still be done with a handle when its observation is over

The verifier cannot see the kind of a handle, so it goes by what the operation does in the runtime for the kinds without a lease. `crates/bork_runtime/tests/uncounted_handles.rs`
runs both rows.

| | operations | after the observation |
|---|---|---|
| takes the bits of the handle | `Clone`, `MoveOut`, a move or a borrow, `Eq`, `IsNone`, `Drop` | accepted; a copy keeps the obligation |
| goes on to the target | `Observe`, `Rehome`, `Store`, `SlotStore`, `Count`, a call that gets it, a closure that captures it or has captured it, a return | refused; a closure that owns its captured handle made one of its own, for its environment |
| reads a slot in an object, or through a borrow | any, also `IsNone` | refused: the slot is in the object |

A handle read from a buffer (`SlotLoad`, `SlotTake`, a view) depends on what the buffer was read from. In a program that is always inside the prelude, behind a call, so this is the
verifier's own caution.

An expired weak handle in a variable has no such obligation (it was made for the variable), so nothing changes for it: `programs/build/arena_refs/elvis_weak.bork`,
`programs/build/adaptive_refs/weak_eq_witnesses.bork`, `weak_expired_to_none.bork`. Plain data is not covered: `x.id` read right after the observation of `x` is released, with no safepoint or call in between, is accepted by the verifier of `main` and by this one. Whether
the object may still be read is decided by SP, which looks at safepoints and calls and has proofs of its own (a rooted object stays readable, #473). It takes an edited MIR: the builder ends an
observation after the last read.

The check hangs on the walker the MIR has (`StmtKind::walk`, `TermKind::walk`) and one `matches!` (`looks_at_target`), where the events of E1 can take its place. The
obligations name what a value lives as long as, not a kind of reference or a shape of the arenas.

## The comparison

`base` is `main` @ `bdea044`, built with `--profile ci --features codegen`, as is this PR.

| `main` | this PR | programs |
|---|---|---|
| use after free | right | 196 |
| refused by the verifier | right: ends with 7, clean audit | 124 |
| right | right | 948 |
| refused by the verifier | refused by the verifier | 240 |
| use after free | use after free (#578) | 28 |
| right | anything else | 0 |

The second set (`observed.tsv`): 1154 programs are right with both compilers, 214 are refused by both (204 with a diagnostic, 10 by the verifier), none is newly refused.

No program of either set ends in a timeout, a panic, another runtime error or a wrong result. All refusals of the first set, before and after, are the verifier's (`invalid MIR`, which the compiler reports as an internal error), none is a
diagnostic about the program: a named handle as the value (`val t = o.me  t`), a handle of the block itself, and a function that returns an object out of a field. The MIR of the
other 1219 `.bork` files of the repository is the same with both compilers; only fixtures of this PR differ.

No change to Conf, T1, SP or I5', to the planner, the runtime, the ABI or the language. No MIR golden and no memory plan changes.

## Where the implementation differs from the approved plan

- Revision 2 named a new variant of `Own` for the observation. It is a separate type instead (`End`): a variant would have been visible
  to every rule that matches owners.
- The transfer names the region the outermost block stands in, not the place the value goes to in the end. Otherwise the left side of a
  `?:` would be made for the destination before the choice. It also makes the two-way decision about `if val` in revision 2 needless.
- The builder adds a transfer where it cannot tell where the object lives, so some programs that ran before have one `Rehome` more:
  `object_moved_in`, `field_of_a_temporary`, `literal_for_a_variable`. It is a move, and the lease count stays the same if the region is older than the target (`counts_if`). If it is younger, an
  `ArenaRef` became `Weak` there and the last lease was gone: PR B.
- Found after the first version of this PR, by comparing both compilers on 1536 generated programs (32 block values, `if` and `when`,
  8 places the value goes to, `Ref`, `ArenaRef` and mixed): an object in a field of a literal was still read after its end (`object_in_a_field`), and
  a literal assigned to a variable was refused (`literal_for_a_variable`). Both came from taking every literal for one built outside the block.
- `when (E.Q(..)) { E.Q(k) => { k.me } .. }` as the value of a block was refused and now runs (`object_in_a_payload`).

## Not in this PR

A handle passed to a call through a `&rw` parameter and stored there (`b.n = same(Node(7, None))`) belongs to #578. A call as the value of
an `if` or a `when` stays refused until #534. An object of the block put into a field of an object from before it (`z.n = same(Node(7, None))`)
is not noticed by the front end: #578, with or without a reference. These are the 28 programs above (`outer_set-*`); `mir/escape.rs` does not follow a value through the result of a call, their MIR is the same
as on `main`, and with a literal in place of the call all 48 are right (`outer_set_lit-*`).

## PR B: the last handle leaves a block

`base` is `main` @ `6b1f5b9`.

- **The route.** The value of an `if val` takes the one of PR A. The value of a `return` is made for the result of the function, whatever blocks and loops it
  goes through. A call is handed on for the arena it was given; if that is the arena of an object that a variable names, the object is copied to a
  temporary after the arguments and before the call. A name from before the block goes on as it is.
- **`keep`** (RFC 0008 §5.5). PR A gave every value that is read from an object of the block a new handle, for the region around the block. If that is younger
  than the target, a `Strong` `ArenaRef` became `Weak`. Now it goes on unchanged, with its lease. The verifier does not take the builder's word for it:
  `kept_handle` in `mir/verify.rs`, `is_region_around` and `conf` in `mir/lease.rs`. Only codegen looks at the kind, when the program runs.
- **`?:`**. The left side is made for the region it stands in if the target is certainly younger.

What PR A lost: 0 without a message where the same code without the block gives 7. An object that is older than the block came back from a call or a closure, or out
of a holder that the block made, or was one of two. Six kinds of it were refused before PR A. All of them are in `kept` of `blocks.py`, and the fixtures `kept_*`.

A proof of where the object is would have repaired a part of them (the contract of a function in revision 2, 19 of 55): which of two objects it is, is not known when the
program is compiled.

**The 25 programs of #534.** 20 give 7 now (`kept_val_of_the_arm`). In the other five the value goes to a `var`, whose handle is `Weak`, as without the block: 0 is right.

**What stays** (`LIMITS` in `blocks.py`): the target of `?:` comes from a call, a closure or a field, or is observed. The right side runs although the left one is there, as on `main` and
before PR A. `docs/memory-model.md` says how to write it. Listed for the review after the
refactoring in #568. And a call in a `return` in a loop that is converted from `ArenaRef` to `Ref`
(`while (true) { return take(k) }`) is still given the arena of the iteration: `None` for the last handle, as on `main`, with or without a block. A call or a `val` as the value of a plain `if` or `when` stays
refused (#534). `m?.f` makes a handle of its own, as before; `if val x = m { x.f }` keeps the one that is there.
