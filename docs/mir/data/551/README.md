# #551: a call of a local binding calls a function that has its name

    KEEP
    CAUSE: which function a call calls was asked three times or more, by name and by type: for the signature, for the HIR, and again after the type checker. A binding whose type did not (yet) say "callable" was passed over
    CONTRACT: INV-12 (RFC 0002 §6): the scope or the construct that makes the call decides the target, once. The type says only whether the call is right
    PROGRAMS: 118, each with a name something else has and with a name nothing has. c99c1a3 gets 58 wrong, now none
    SEARCH: 5544 combinations of a signature of the global, a type of the parameter and a way to pass the argument. All were compared, 5513 are decided and right: 757 SAME_MIR, 2557 SAME_REFUSAL,
            2199 EXPECTED_FIX. The other 31 are KNOWN_ICE_557: the compiler stops with an internal error with either name, and so did c99c1a3 (with the taken name in 22; it refused the other 9 by the
            mistake of #551). That is no pass
    CORPUS: 826 programs: 535 with the same machine code, 285 refused with the same words, 6 expected fixes, which are the six new programs
    FNONCE: 504 programs: no new way to run an `FnOnce` twice, no right program lost. 172 known mistakes of c99c1a3 are still there (#555). They are listed by name and are no pass
    MUTATIONS: 52 of 52 of the compiler and 29 of 29 of the scripts caught
    WORK: no new walk. An unknown type that is called costs 25 lookups, for 100, 1000 and 10,000 of them; the first version of this change needed n²/2
    SEPARATE: #555, calls through a value do not check the ownership of their arguments; #557, a number read after `move`; #558, a closure that writes and moves loses the write. All with any name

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
- The type of a binding is settled before it is asked. If it is an inference variable the call is refused: ``cannot call `f`: its type is not known here; annotate the binding with a function type``. More below. A number that is still a literal is "not callable (has type i32)".
- The kind of a closure whose type was found on the way is looked up (`callable_kind`), or an `FnMut` called in a closure would have made that an `Fn`.

### An unknown type is reported once

The report belongs to the binding (`Binding::unknown_call`), so a second call of it says nothing new. The open type goes on a list, and at the end of the body `report_uninferred`, which walks over all
open types anyway, leaves out its message for those on it. It compares what stands for each type **then**: two open types may have become one since, and one that was found later is no longer open.
Only the message is left out. Every entry is checked as before (a type parameter that turned out to be a borrow is still an error), a parameter that nobody calls is still reported, and two parameters
that get the same type later are two mistakes.

The first version took the entries of that type out of the list at each report. That walked over all of them (n²/2) and dropped the later check with them.

### The closure around a call of a field

RFC 0007 §3.2: calling a captured callable makes the closure at least as strong as that one. `captures.rs` did so only if a name holds the callable. `{ -> this.on(1) }` was an `Fn` with an `FnMut` in `on`,
on c99c1a3 as well; the bare `on(1)` of this change would have been a second way to write the mistake. Now the callee is asked for its kind, which is in its type, so there is nothing to look up. An object
the closure makes itself is its own.

- **`FnMut`:** the closure is an `FnMut` and has its captures by address, as one that assigns to the field. **A changed result:** in `var x = 1  val c = { -> k.on(x) }  x = 5  c()` the call sees 5; it saw a copy, 1. With
  a parameter `on: FnMut(..)` it is 5 on c99c1a3 too. No program of the corpus does it.
- **`FnOnce`:** the closure is an `FnOnce`: an `Fn` or `FnMut` bound refuses it, also behind the name of another closure. How it takes its captures is what it was on c99c1a3.

### What is only for now, and until when

RFC 0007 is not changed by any of this. The proposal is in #555.

| limit | where | why | goes when |
|---|---|---|---|
| the type of a closure says `FnOnce`, and how it takes its captures is kept apart (`capture_kind`) | `typeck/captures.rs`, `TyCtx::closure_capture_kind` | an `FnOnce` has copies of all its captures, and what it writes to them is lost (#558). One commit had these closures as `FnOnce` in both senses, and 52 became 2; the next as `FnMut` in both, and they could run twice | #558: each capture says how it is taken |
| the bare call `o()` of an `FnOnce` field is refused | `check_bare_field_call` | nothing shows that it runs once: the method may be called twice. New syntax of this change, so it would be a new way to the mistake | #555: the call of an `FnOnce` field uses up an object that is proven to be owned and to have no alias. Then `o()` and `this.o()` get the same rule |
| a name with an inferred `FnOnce` type cannot be called | `check_local_call` | before this change an inferred type could not be called at all, so this would be a new way too. With the type written down it is as before | #555: the call of an `FnOnce` moves the name |

`shortcut:` marks the three places in the code. None of them may go before `known_555.txt` is empty.

### An `FnOnce` that runs twice

`K(move { -> take(move n) })` and two calls of `k.o()` end with 60: 6, and then nothing, where the second call should be an error. c99c1a3 accepts that, and so does this change. What it must not do is open
another way there. `fnonce.py` asks: 18 ways a name or a field comes to hold an `FnOnce` (parameters, bounds, aliases, fields through `this`, bare, of an object, of an object in an object, behind an `ArenaRef`
or a `Ref`, a type found late) x 28 uses (twice, loops, branches, closures in closures, behind one and two names, handed on, wrapped in an object with an `FnOnce`, `FnMut` or `Fn` field).

| of 504 programs with an `FnOnce` | |
|---|---|
| a new way: BASE refuses it, NEW accepts it | **0**. There was one until this was asked: a type found late |
| a right program that is lost | **0** |
| right, accepted by both with the same result | 129 |
| **KNOWN_555**: it runs more than once, accepted by both | **172, listed by name in `known_555.txt`. Mistakes, and no pass.** One that is not in the list is a FAIL, and one that is gone has to be taken out |
| refused now, accepted by BASE | 48, all against the contract: 36 run it more than once, 12 run it once but hand it on as an `Fn` or `FnMut`, which may be called again |
| refused by both | 155: 116 run it more than once, 24 hand it on as something else, and 15 would be right: the bare call of a field (7), the inferred type (7) and a value of a bounded type handed on as `FnOnce() -> i32` (1) |

The first count, with a smaller set, was 102 programs: BASE accepted 68, NEW 40, 12 of these against the contract. The 28 that were refused then are the same kinds: 20 run the `FnOnce` more than once (an `Fn` or
`FnMut` bound, also behind a name and nested), 8 run it once and hand it on as `() -> i32` or `FnMut() -> i32`. No right program among them.

The other 336 programs have an `Fn` or an `FnMut` in the field, and no rule about `FnOnce` touches them: 12 are refused now because the closure is an `FnMut` where an `Fn` is asked for, 42 are accepted now because
they call the field by its bare name.

What remains of #555: the 172, a call through a `Ref` (`if val x = k { x.on(1) }`, which leaves the closure an `Fn`, as an assignment through a `Ref` does), an alias of an `FnMut` field, the owned arguments.

**What was accepted and is refused now.** Each called or judged the wrong thing before; no program of the corpus does any of it:

- a call of a local or a field that is no function, where a function, a class or a builtin of that name exists;
- a call of a binding whose type is not known there, where a function of that name exists;
- type arguments for a local or a field, `f::<i32>(1)`, where a generic function `f` exists;
- `s = concat(t, "c")` with a local `concat`, where the bytes of the result may live in an arena that ends before `s`: it was taken for the builtin, which makes a new string;
- a closure for an `Fn` bound that calls a captured `FnMut`, if the type of that one was found on the way (it called the global function before);
- a closure that calls an `FnMut` held by a field, where an `Fn` is asked for: an `Fn` bound, a parameter or annotated `val` of type `() -> i32`. It is refused as well where it is passed to a method of the
  same object, `this.twice({ -> this.on(1) })`: it writes `this` while the call borrows it. An assignment to the field in the place of the call is refused in the same places. This is not about the name;
- a closure that calls an `FnOnce` held by a field, where an `Fn` or an `FnMut` is asked for. Nor is this.

## The tests

`tests/fixtures/call_targets.txt` has the programs, with `@` for the name. `tests/call_targets.rs` asks:

1. With the name something else has and with a free one of the same length: the same MIR, or the same diagnostics at the same places, and those the header asks for. What is wrong with a binding is said once and points at the call.
2. In every program that calls its binding there is a `CallClosure` and no `Call` of the function with its name, and the verifier accepts it.
   In HIR `direct_callee` says the same (`the_callee_of_a_call_says_what_is_called`).
3. `bork FILE` and `bork build` accept and refuse the same programs with the same words; the programs end with their exit code, on the release runtime and on the debug runtime under the lease audit.

`programs.tsv` is what both compilers make of each program (`programs.py`). `search.py` makes 5544 more. Sema was asked separately whether its scope knows every kind of binding and forgets it at the right place (block, `for`, `while`, `if val`, `when`, closure, `move` block, another function): 17 programs, three of them are in the fixture. ### The search

`search.py` gives a verdict for every program and ends with 0 only if all 5544 have one and none is FAIL, BLOCKED or NOT_RUN. It compares both names with NEW, the free name with BASE, and looks for the
call through the value in the MIR of `go`. A compiler that dies, says "internal error" with whatever exit code, or refuses without a diagnostic has refused nothing (`verdict.py`, also used by `compare.py`
and `programs.py`). The 31 programs of #557 are listed by name in `known_557.txt`, with what BASE does with the taken name, and the error has to be the exact one: a new one is a FAIL also if an old one is gone, and an old one that ends in another way is a
FAIL until it is taken off the list. `search.tsv.gz` has the row of each program, and of the fixes what BASE did.

`test_search.py` runs the scripts with compilers that are shell scripts: killed, the same panic twice, an internal error with exit 1, no diagnostic, an internal error with exit 0, a time out, a MIR without the call or with the call
elsewhere, another result, programs missing, the listed error and a new one in its place. `mutate_harness.py` takes the checks out one at a time.

(The first version never called the function in question from `main`, so there was no MIR to compare. The review found that.)

## The work

The scope is asked once for a call of a local, where it was asked twice to four times. In a method a call of a top-level name also looks through the fields of the class, as every bare name does.

Reports about unknown types, counted (`reporting_unknown_types_takes_linear_work`): `n` closures in one function, each with a parameter of unknown type, in the whole type checker.

| lookups of a type | n = 100 | 1000 | 2000 | 10,000 |
|---|---|---|---|---|
| first version, the parameter is not called | 2,606 | 26,006 | 52,006 | |
| first version, it is called | 7,156 | 521,506 | 2,043,006 | |
| now, it is not called | 2,602 | 26,002 | | 260,002 |
| now, it is called | 2,502 | 25,002 | | 250,002 |

(The program of the first two rows has one variable more.) Every entry of the list that is visited costs one lookup, so the difference between the first two rows is the visits: about n²/2. A program without such a call pays for an empty list.

| `bork FILE`, calls in one function | 1000 | 2000 | 4000 |
|---|---|---|---|
| of a binding, BASE / now | 194 / 192 ms | 612 / 616 ms | 2192 / 2195 ms |
| of a function | 181 / 187 ms | 604 / 579 ms | 2066 / 2049 ms |
| refused | 82 / 75 ms | 224 / 220 ms | 746 / 740 ms |

Dev profile, best of three. That four times the calls take ten times as long is #537 and no part of this.

## Limits

- A signature is not inferred from a call. `Cell({ f -> f(1) })` needs an annotation, also where only one type is possible.
- A call through a value does not check who owns its arguments, an `FnOnce` can be called twice, and an alias of a field hides its kind: #555, on BASE with any name.
- A closure that writes a capture and moves another one loses the write: #558, on BASE too.
- A number that is read after `move` is an internal compiler error: #557, on BASE too.
- `None(..)` is the literal `None` in a call, also with a binding `None`: refused with "only named functions can be called".

## Files

`compare.py`, `compare.tsv`: the corpus, with the old and the new outcome of the expected fixes written down. `programs.py`, `programs.tsv`: the programs. `search.py`, `known_557.txt`, `search.tsv.gz`: the
combinations. `verdict.py`: how a run of a compiler ended. `test_search.py`, `mutate_harness.py`, `mutations_harness.txt`: the tests of the scripts. `fnonce.py`, `known_555.txt`, `fnonce.tsv`: the ways to an `FnOnce` and what is done with it. `mutate.py`, `mutations.txt`: the mutations of the
compiler with the tests that caught them. CI does not run what is in this directory.
