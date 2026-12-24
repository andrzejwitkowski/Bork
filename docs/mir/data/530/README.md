# #530: a valid program refused because of an unrelated scoped object

    KEEP
    CONTRACT: closed. The type alone was not enough: 13 counterexamples, each now a test
    PROGRAMS: the 8 refused shapes of the issue and 18 more, in two programs, build and run in 14 configurations each: 28 runs, 0 FAIL
    CORPUS: 813 programs, 526 with the same machine code, 285 refused with the same words, 2 expected differences (the new programs)
    MUTATIONS: 52 of 52 caught
    NOT IN HERE: an `ArenaRef` field converted beside a scoped object is still refused, #532 (D2). Found on the way: #533, #534, #535

The invariant and its proof are in RFC 0008 §17.1, "What an adaptive `Ref` may target". This file is the audit behind them and the evidence.

## The invariant

> While `adap_open` is false at a point of an activation, no `Ref<T>` that exists, wherever it is stored, targets a `DynamicScoped` arena this activation made.

It is about the scoped arenas of the running body only. It is not I5′: a lexical target, or an arena of another activation, is left to that activation and to the assertion of the runtime.

## Why the type was not enough

The prototype of the issue trusted the type `Ref<T>` and checked `Create`, `Rehome`, `Store` and `SlotStore` where they are. In each program below the arena of an `N` is edited to be scoped in an inner block of `main`, as if the planner had made a mistake, and the `Ref<N>` is then stored outside it. `main` before #530 refuses all of them (the test passes there).

| how the `Ref<N>` is made | found by |
|---|---|
| a callee converts a field of its parameter, `fun get(h: &H): Ref<N> { return h.link }` | the audit; the prototype accepts it |
| a callee converts its parameter object | the audit; the prototype accepts it |
| a callee writes it into a field | the audit; the prototype accepts it |
| through a callee without scoped arenas of its own | the audit; the prototype accepts it |
| through a recursive callee, in a closure, in a recursive callee of a closure | the audit |
| an object that `id(move n)` handed on: at once, through a local, first as an `ArenaRef`, into another callee | a mutation no test caught, in the first version of this change |
| through a variable a closure captured by address; through a field another callee wrote | the search for more facts of that kind; the second was refused already |

They are `a_ref_made_by_a_callee_out_of_an_arena_of_its_caller_is_still_refused` in `tests/executable_gate.rs`.

## Where a `Ref<T>` comes from

E = establishes the invariant, P = preserves it. Before #530 nothing established it.

| operation | source of the value | check before | E / P | added |
|---|---|---|---|---|
| `Create`, adaptive | an object | Conf, the flag against the slot | **E** | the target: I5' error, `adap_open`, or the contract; the object has the type of the target |
| `Rehome`, adaptive | an `ArenaRef` | Conf, the flag | **E** | the same, from the tracked target of the `ArenaRef` |
| `Rehome`, adaptive | a `Ref` | Conf, the flag | P | the target type is the same |
| `Rehome`, plain | a `Ref` | Conf, the flag | makes an `ArenaRef` | it keeps the target set, `NotScoped` included |
| `Store` | a reference | Conf, the flag against the slot, **not the type of the value** | P | value and slot have the same type |
| `SlotStore`, `SlotLoad`, `SlotTake` | an element | the same type, for references | P | the same type for every element that holds one |
| `SlotView`, `SlotViewRw`, `BufGrow`, `SegGrow` | a buffer | codegen only | P | the same type |
| `Clone`, `MoveOut` | a reference | the same type | P | |
| `Assign`, `Move` | any place | **none** for a bare variable; into a field only `Store` | P | the same type |
| `Borrow`, `Promote`, `Slice`, `match` bindings | any place | codegen only, or none | P | the same type |
| `CopyInto` (array, `Vec`, enum, nullable, closure) | a value that holds references | codegen only | P | the same type; the glue takes the flag from the element type |
| `Observe` | a reference | none | the object is read by its class | the object has the type of the target |
| arithmetic, `Len`, `Cast` | | none | make no handle | no destination that holds one |
| `None` | a constant | | P | no target |
| `Call`: arguments, result | a caller, a callee | **none** | P for the values, E for what the callee does | types against the signature of the body; `Summaries::adapts` |
| `CallClosure`: arguments, result | | arity, in codegen | the same | types against the signature of the callable; `closures_keep` |
| `Closure`: captures | variables | Conf for owned references | P | types against the first parameters of the body; the rest of its signature against the type of the closure |
| `Return` | the `Return` local | none | P | its type is the signature every caller is checked against |
| fields, enum payloads, elements | memory | the class table | P | one table for the program |
| generics | | monomorphized before MIR | P | an instance has its own signature |
| runtime glue, the collector, unsafe code | | §17.0 | P | unsafe code uses the slot operations above; there is no other way to MIR, and no FFI |

Guarantees taken from earlier stages, and why: the class table and `RetOrigin::Fresh` (built once by the builder and the planner; the whole pass rests on them already), monomorphization (a `Param` or `Projection` left over may hold anything, so a difference there is an error), and the type checker's "cannot assign to borrow binding" (without it a callee could rebind a variable of its caller, whose facts would be stale).

On the 530 programs of the corpus that check, and the sources in the tests, about 65,000 flows were compared before the rule was written: they differ only where a closure becomes a function type of the same signature, and in tests that break the MIR on purpose.

## Who reads `Own`

| reader | what `NotScoped` is there |
|---|---|
| `expand`, and so Conf, `leaves_body`, `outlives`, the registration of an observation | none of the scoped arenas of this body |
| `conf`, the exemptions by order | does not switch them off for the other targets of the set, as `AnyScoped` does |
| `Observe` | no owner of the object |
| `identity`, `prove_owner`, `provably_disjoint` | no identity, disjoint from nothing |
| `target_pairs`, `chain`, `field_read_pv` (SP) | unknown |
| `outlives_holder` | not proven to outlive anything |
| `ref_target_of`, `cap_target_of` | not a fresh result: no summary |
| `frefs` (what a field holds) | kept, and no poison: it says no less about a later read |
| join | a member of the set like any other; with `AnyScoped` on the other path both stay, and `expand` gives every scoped arena |

`adap_open` only grows: OR at a join, never cleared. `placed` only shrinks at a join. The state gets one bit and one set, so the height of the lattice grows by the number of locals plus one and the fixpoint still ends.

## Checks

| | |
|---|---|
| the tests on `main` before #530 | the counterexamples are refused there too; the other five new tests of `tests/executable_gate.rs` fail there |
| the programs | `matrix.py`, `matrix.txt`: release and debug runtime with the lease audit, off, tracing, rc, rc-hybrid, each also EAGER. The audit finds nothing and nothing is left |
| the corpus | `compare.py`, `compare.txt`, `compare.tsv`: the loaded sections of the executables, linked with one runtime archive |
| the mutations | `mutate.py`, `mutations.txt`. The runs before the last found three things. One mutation nothing caught was a hole in the proof (`placed`). One was a second check of closures that capture by address, which nothing needs; it is gone. One was a missing test: a handle that waits as an argument while a block with a scoped arena runs |
| the work | counted: 10,000 flows for 10,000 statements; a chain of 1000 functions takes 2001 analyses and a recursive component of 1000 takes 1001, both as before; 2001 instead of 1001 if the component adapts |
| the cost | `bork build --emit-mir` of 79 programs with the unoptimized compiler: 3.63 s of user time, 3.53 s before, medians of 5. The runs of one compiler differ by more (3.42 to 4.06 s) |

The text of the LLVM IR cannot be compared: for 168 programs the compiler of `main` writes another text on every run, with the same machine code.

NOT_RUN: a benchmark. No program that was accepted before has other machine code.
