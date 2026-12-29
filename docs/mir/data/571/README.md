# #571: the `Fresh` claims the verifier does not honour

Plan: [revision 2](https://github.com/andrzejwitkowski/Bork/issues/571#issuecomment-8182003997). Base `main` @ `ffd9e7d6`.
For #576: every row is a claim its proof may win back.

`fresh.tsv` has one row for each call that the planner marks `Fresh` in the `.bork` files of `programs/` and `tests/`
that reach the executable MIR: program, body, callee, and what the arguments can hold, by the type of the local each is
read from. `handle`: something holds an object, a reference, a container or a callable. `text`: arena storage but no
handle. `none`: neither. None of them is honoured, whatever the class.

To write it again (the first line has the totals):

```sh
RUST_MIN_STACK=67108864 scripts/guarded.sh cargo test --test result_origin fresh_claims -- --ignored
```
