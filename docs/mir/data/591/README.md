# #591: a reference that leaves a block as its value

Plan: [revision 1](https://github.com/andrzejwitkowski/Bork/issues/591#issuecomment-8142961377),
[revision 2](https://github.com/andrzejwitkowski/Bork/issues/591#issuecomment-8143450161) and its
[resolution](https://github.com/andrzejwitkowski/Bork/issues/591#issuecomment-8143831140). Base `main` @ `4f1397e`.
PR A is the use after free: a handle read from a field of an object of the block, handed out by an `if` or a `when`. PR B is
the lost objects (`return`, `if val`, loops).

| file | |
|---|---|
| `base.tsv` | what the compiler before this PR did with every program of `tests/fixtures/block_values`: `-g`, `BORK_ADAPTIVE_GC=off`, lease audit. The binary was built from `cafc8d5`; up to `4f1397e` only the PGO manifest changed in `src` and `crates` |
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

No change to Conf, T1, SP or I5', to the planner, the runtime, the ABI or the language. No MIR golden and no memory plan changes.

## Where the implementation differs from the approved plan

- Revision 2 named a new variant of `Own` for the observation. It is a separate type instead (`End`): a variant would have been visible
  to every rule that matches owners.
- The transfer names the region the outermost block stands in, not the place the value goes to in the end. Otherwise the left side of a
  `?:` would be made for the destination before the choice. It also makes the two-way decision about `if val` in revision 2 needless.
- The builder adds a transfer where it cannot tell where the object lives, so some programs that ran before have one `Rehome` more:
  `object_moved_in`, `field_of_a_temporary`, `literal_for_a_variable`. It is a move: the lease count stays the same (`counts_if`).
- Found after the first version of this PR, by comparing both compilers on 1536 generated programs (32 block values, `if` and `when`,
  8 places the value goes to, `Ref`, `ArenaRef` and mixed): an object in a field of a literal was still read after its end (`object_in_a_field`), and
  a literal assigned to a variable was refused (`literal_for_a_variable`). Both came from taking every literal for one built outside the block.
  Now 196 of the programs run that read freed memory before, 124 that were refused, none is newly refused, and the 28 that still read
  freed memory are all of the #578 shape below.
- `when (E.Q(..)) { E.Q(k) => { k.me } .. }` as the value of a block was refused and now runs (`object_in_a_payload`).

## Not in this PR

A handle passed to a call through a `&rw` parameter and stored there (`b.n = same(Node(7, None))`) belongs to #578. A call as the value of
an `if` or a `when` stays refused until #534. An object of the block put into a field of an object from before it (`z.n = same(Node(7, None))`)
is not noticed by the front end: #578, with or without a reference.
