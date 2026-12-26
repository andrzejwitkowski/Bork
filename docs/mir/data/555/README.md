# #555 B (M4): an `FnOnce` that comes out of a container runs twice

    KEEP
    CAUSE: an object, an enum or an optional can have an alias without `move` (`val j = k`), and a read of what it holds leaves it there. So a field, a payload or a `T?` gave the same `FnOnce` as often as asked
    CONTRACT: nothing takes an `FnOnce` out of a container, by a call or by a read (D-M4-1, D-M4-4). A copy of the container and a view of what it holds stay legal. A pattern that is a name alone moves the whole value
    ROUTES: the 27 programs that M3 left, and 56 of the audit: 50 that fae8edf ran twice, 6 (`!!`, `?:`) that `check` took and `build` left with an internal error. All are refused by `check`, the LSP and `build`
    VERIFIER: with the rule of the type checker turned off, all 83 get to the MIR verifier, and it refuses each for the `FnOnce` that leaves its container
    CORPUS: 826 programs: 538 with the same machine code, 288 refused with the same words, no difference
    FNONCE: 896 programs: 0 FAIL, 0 LOST, `known_555.txt` is empty. 81 that run it once are refused on purpose, by name and by error (`refused_d3.txt`, frozen before the rule was written)
    MUTATIONS: 46 of 46 of the compiler (`mutations.txt`) and 41 of 41 of the scripts caught
    WORK: no new walk. One question for each read of a field, `!!`, `?:` and name in a pattern, up to 10,000 of each; none in a body without these. One typed place for each operand that is a projection
    NOT IN HERE: a name with an inferred `FnOnce` type still cannot be called (M6), RFC 0007 still has the text from before (M5), and `!!` and `?:` on a plain `(() -> i32)?` still end in an internal error

Base fae8edf, one runtime archive for both (sha256 e997f09815c5cd90..). No change to the runtime, the ABI, or the machine code of a program that was accepted.

## The two rules

**The type checker** (`HirExpr::fnonce_takes`, `src/hir/resolve.rs`) looks at a field, `?.`, `!!`, `?:` and the names inside a pattern, in the two rewrites that were there: when a body is solved
(`settle_body`, which also knows the bound `F: FnOnce`) and on every instance (`mono.rs`). `r?.o` makes a new optional around an `FnOnce`, but copies an `FnOnce?` that is there. Its own type is the same for
both, so the node says what the field holds (`field_ty`), and the substitution and the normalization of an instance reach that as they reach any type. How the class writes the field says nothing: `T?` with an
`FnOnce` and `T` with an `FnOnce?` are the same field. The first version asked the declaration, and refused the second, which fae8edf builds.

**The verifier** (`src/mir/verify.rs`) trusts the types of the locals, `Body::classes` and the kinds of the closures, and nothing the type checker decided about this:

- no operand, `Copy`, `Move` or `Reborrow`, and no `CopyInto`, `Promote`, slot read or binding of a `Match` gives an owned `FnOnce` from a projection. The type at its end decides;
- a borrow of an `FnOnce` stays a borrow: it is not called, and it does not flow into an owner;
- a `Match` that binds a bare `FnOnce` by value moves it, on the edge to that arm alone. Before, `match _8 { bind _10=_8 }` left `_8` as it was, and only sema stopped the second use;
- what an arm binds, an `FnOnce` or any other value, is assigned on that edge as well. `TermKind::walk` names the bindings of all arms, and the verifier took each for assigned, and for not moved, in every arm. The
  walk is as it was, for the analyses that share it: `check_values` gives each edge a state of its own before the edges meet (`edge_state`), with the joins that were there.

`h.o == None` bound the payload by value and never read it. For an `FnOnce` it binds nothing now; the verifier would have refused a legal program.

## What is refused though it runs once

Besides the 81: `when (E.A(move c))`, `if val g = (Some(move c))`, `when (move e)`, `when (mk())` and a `for` over an iterator with `Item = FnOnce` (`d4_*` in `tests/fnonce_fields.rs`). Neither a call nor `move`
proves one owner, and a literal gets no exception (D3). No program of the corpus does any of it.

## What the harness takes for a refusal

`fnonce.py` keeps the verdict of `verdict.py`. An internal error, a panic, a signal, a time out or an end without a word is never the refusal that is asked for, whatever the compiler said beside it. The one
exception is BASE at the six programs with `!!` and `?:`, for which the ledger says that it dies.

## The files

`mutate.py`, `mutations.txt`: every part taken out or turned around. The programs are `tests/fixtures/fnonce_fields`, read by `tests/fnonce_fields.rs`, by `src/mir/tests/fnonce.rs` (the verifier alone) and by
`../551/fnonce.py`. `../555-m3-ledger.tsv` names the test of each.
