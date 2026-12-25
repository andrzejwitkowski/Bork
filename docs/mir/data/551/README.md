# #551: a call of a local binding calls a function that has its name

    KEEP
    CAUSE: which function a call calls was asked three times or more, by name and by type: for the signature, for the HIR, and again after the type checker. A binding whose type did not (yet) say "callable" was passed over
    CONTRACT: INV-12 (RFC 0002 §6): the scope or the construct that makes the call decides the target, once. The type says only whether the call is right
    PROGRAMS: 92, each with a name something else has and with a name nothing has. c99c1a3 gets 43 wrong, now none
    SEARCH: 5544 combinations of a signature of the global, a type of the parameter and a way to pass the argument: with either name the same MIR or the same words
    CORPUS: 825 programs: 535 with the same machine code, 285 refused with the same words, 5 expected fixes, which are the five new programs
    MUTATIONS: 33 of 33 caught. The first run caught 27; the six others were gaps in the programs, and closing them found one more mistake in the change (a bare field call was not one for sema)
    WORK: no new walk. Time for 1000 to 4000 calls in one function as before
    SEPARATE: #555, calls through a value do not check the ownership of their arguments (with any name)

BASE is c99c1a3, one runtime archive for both (sha256 e997f09815c5cd90..). No change to the runtime, the ABI, or what HIR and MIR look like.

## The audit

How each path found its target in BASE. A: calls the wrong thing silently. B: refuses a right program. C: a wrong or missing diagnostic. D: right.

| path | who finds the target | who checks the types | asks the name again | could it be the wrong one |
|---|---|---|---|---|
| `callee_signature`, a local | the binding, **if** `callable_sig` says so | `finish_call` | yes, `build_call` | A: any other type fell through to `fun_sig`: unknown, a number, `bool`, `String`, a `T` |
| `local_callable_sig` | the type as bound, not settled | | | A: a type found by an earlier statement counted as unknown |
| `callable_sig` | | functions, closures, `Fn*` bounds | no | D |
| `build_call` | asks `local_callable_sig` for the name | | yes | the two answers agreed only because neither settled the type. With `settle` in one of them an argument could have changed the answer between the two |
| `is_generic_fn` | the function of that name, not looking for a local | | yes, twice | A: `f::<i32>(1)` of a local was accepted when a generic `f` existed; its result got the expected type as a hint |
| `check_call`: `Vec::<T>()` | the class `Vec`, before anything else | | no | C: a local `Vec` |
| `check_call`: buffer primitives | local and method first | `check_buf_primitive` | no | D |
| `check_call`: a method | `implicit_method`, local first | `check_method_call` | no | D |
| `check_call`: a field | nobody | | | A: `f(1)` in a class with a field `f` called the function `f`; without one it was "unknown function" (B), though `this.f(1)` works |
| `check_call`: a constructor | the class, not looking for a local | `check_construct` | no | A with fitting types, B otherwise |
| `check_call`: `strongCount`, `weakCount`, `stringFromUtf8` | the builtin, not looking for a local | `check_builtin_call` | yes, `build_call` | A for a number (`exit 2`), B for a closure with other parameters. With fitting types `build_call` found the local |
| `finish_call`, `check_argument`: `print`, `println`, `concat` | the text of the name | the overloads of the builtin | yes | a local `print` took a `String` for an `i32`: LLVM panicked |
| `check_factory_call` | the factory, on purpose | `finish_call` | yes, corrected afterwards | D for the call. B: `captures.rs` took the factory for a use of the local `vecNew` |
| operators | the trait method, `Eq.eq` | `solve::require` | yes, by a name no binding can have | D |
| trait methods, methods | the receiver, `K.m` | `finish_call` | the same | D |
| a field with a receiver, `k.on(1)` | the field | `finish_call` | the same, the callee is put in afterwards | D |
| prelude functions (`iter`, `fold`, ..) | as any function | | | as any function |
| sema, `walk_call` | classes, functions and builtins by name, not looking for a local | the ownership of the arguments | yes | B: "use `move x`" of the function's signature |
| `return_rules`, `escape` | `concat` by name | the arena of a string | yes | **A**: `s = concat(t, "c")` of a local was taken for a new string, so an `s` with bytes in a dead arena was accepted. B: returning one |
| MIR: `print` arguments, `vecNew`, `push` | by name, some looked at `UseKind` | the arena of a value | yes | another arena than with another name; one right program was refused by the verifier |
| monomorphization, `mir/build/expr.rs` `call` | `UseKind::Copy` of the callee | | no | D |

`docs/language.md` had the rule already ("a bare name resolves to a local or parameter first, then a field or method of the class, then a top-level function or class"), so all of A is a mistake and no decision about the language. It now says that this holds for calls too.

## The change

- `check_call` asks the scope first: a binding goes to `check_local_call` and never comes back; a method or a field goes to `this`; the rest of the function sees only names of the top level, so the checks for a local in four places are gone. `check_function_call` is the one way to a function, for a name and for the factory of a vector.
- `CallTarget` (`Local`, `Direct`) goes from there through `finish_call` to `build_call`, which writes it down as before (`UseKind::Copy` for a local). Whether it is a builtin with overloads is asked of the target.
- `HirExpr::direct_callee` is the one question afterwards: `captures`, `return_rules`, `escape`, `mono`, the MIR builder. Sema works on the AST and asks its own scope and the members typeck recorded.
- The type of a binding is settled before it is asked. If it is an inference variable the call is refused: ``cannot call `f`: its type is not known here; annotate the binding with a function type``, once, and nothing is added at the end of the body. A number that is still a literal is "not callable (has type i32)".
- The kind of a closure whose type was found on the way is looked up (`callable_kind`), or an `FnMut` called in a closure would have made that an `Fn`.

**What was accepted and is refused now**, besides calls of a local that cannot be called: `f(1)` in a method of a class with a field `f` that is no function, where a function `f` exists; and `P(1)` where a local `P` is no function and `P` is a class. Both follow from the rule; no program of the corpus does it.

## The tests

`tests/fixtures/call_targets.txt` has the programs, with `@` for the name. `tests/call_targets.rs` asks:

1. With the name something else has and with a free one of the same length: the same MIR, or the same diagnostics at the same places, and those the header asks for. What is wrong with a binding is said once and points at the call.
2. In every program that calls its binding there is a `CallClosure` and no `Call` of the function with its name, and the verifier accepts it.
3. `bork FILE` and `bork build` accept and refuse the same programs with the same words; the programs end with their exit code, on the release runtime and on the debug runtime under the lease audit.

`programs.tsv` is what both compilers make of each program (`programs.py`). `search.py` makes 5544 more. Its output for the new compiler is one line: `{'same': 5544, 'accepted': 1333, 'refused': 4211}`.

## The work

The scope is asked once for a call of a local, where it was asked twice to four times. In a method a call of a top-level name also looks through the fields of the class, as every bare name does. The report about an unknown type looks through the open type parameters of the function; this happens only for a program that is refused.

| `bork FILE`, calls in one function | 1000 | 2000 | 4000 |
|---|---|---|---|
| of a binding, BASE / now | 194 / 192 ms | 612 / 616 ms | 2192 / 2195 ms |
| of a function | 181 / 187 ms | 604 / 579 ms | 2066 / 2049 ms |
| refused | 82 / 75 ms | 224 / 220 ms | 746 / 740 ms |

Dev profile, best of three. That four times the calls take ten times as long is #537 and no part of this.

## Limits

- A signature is not inferred from a call. `Cell({ f -> f(1) })` needs an annotation, also where only one type is possible.
- A call through a value does not check who owns its arguments, and an `FnOnce` can be called twice: #555, on BASE with any name.
- `None(..)` is the literal `None` in a call, also with a binding `None`: refused with "only named functions can be called".

## Files

`compare.py`, `compare.tsv`: the corpus, with the old and the new outcome of the expected fixes written down. `programs.py`, `programs.tsv`: the programs. `search.py`: the combinations. `mutate.py`, `mutations.txt`: the mutations with the tests that caught them.
