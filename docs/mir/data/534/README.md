# #534: a call or a name as the value of an `if` or a `when`

Plan: [revision 3](https://github.com/andrzejwitkowski/Bork/issues/534#issuecomment-8154671144) and its
[supplement](https://github.com/andrzejwitkowski/Bork/issues/534#issuecomment-8155296194), which wins where they differ.
Base `main` @ `a69ab80d`.

A call, or a name of the arm, is handed out of a plain block the way an `if val` hands it out, if the handle is made for a place
that is certainly not younger than the region around the block (`stays` in `mir/build/leave.rs`): the result of the function, a
region around that one, or a variable of it. A field of an object is such a place only when its arena is one of those. Otherwise the
MIR is what it was and the verifier refuses, so no program that was refused now ends wrong. The verifier, the planner, the runtime,
the ABI and the language are unchanged, and the MIR of every program that `main` accepted is the same.

## What stays refused

`refused.tsv` names every program of the generated sets that is still refused, to be judged again after the refactoring (#568):

| set | programs | why |
|---|---|---|
| `../591/blocks.py` | 20 | a plain block to the left of `?:`, assigned to a field of an object of the region, from a call, from a closure, in a field or observed |
| `../591/programs.py` | 28 | the value goes to a field of such an object (the `store` sinks) |
| `../591/programs.py` | 56 | SP cannot prove the object (`call_inner`, `enum` in a loop): refused before, another cause, not #534 |

The same holds for `old.peer = if (c) { val t = take(&rw k)  t } else { None }` with `old: &rw K`: the age of the caller's object is not
known. A `val` takes the value of the block, and can be stored after it.

## Known and not changed

- `y.a = if val z = a { val t = take(&rw k)  println(idOf(t))  t } else { None }` with a `y` that is younger than the object prints 0
  for `ArenaRef`, as on `main`: the handle is made for `y` when `t` is bound.
- A `var` of the arm that is written is `Weak` for an object older than the arm, as in a statement `if` (`var_of_the_block`, RFC 0008 §5.2).
  The initialiser of a `val` is made for where the block goes, as in an `if val` (`init_of_the_block`, §5.5).

## Checks

`../591/blocks.py --modes`: 4584 programs, 0 bad, in release and with `-g` under every collector. `programs.py` and `observed` against
`main`: 0 worse or wrong. The new mutations are at the end of `../591/mutate.py`.
