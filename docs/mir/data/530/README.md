# #530: a valid program refused because of an unrelated scoped object

    KEEP
    CONTRACT: closed. The type alone was not enough: 20 programs that must stay refused, each now a test
    PLANNER MISTAKES: each of 385 free arenas of the corpus made scoped in turn. Everything `main` refuses is still refused but one, which is right; 5 that `main` accepts are refused now
    PROGRAMS: the 8 refused shapes of the issue and 18 more, in two programs, build and run in 14 configurations each: 28 runs, 0 FAIL
    CORPUS: 814 programs, 527 with the same machine code, 285 refused with the same words, 2 expected differences (the new programs)
    MUTATIONS: 70 of 70 caught, two of them the full walks over the contracts
    WORK: grows with the bodies in 8 shapes of call graphs up to 12,000 bodies. Before: 72 million entries of contracts looked at in one of them, now 210,000
    TIME: as before on the corpus, for `bork build` and for the analyses of the MIR alone; up to twice for the contracts of recursive functions that convert references
    NOT IN HERE: an `ArenaRef` field converted beside a scoped object is still refused, #532 (D2). Found on the way: #533, #534, #535, #537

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
| over a variable that held a narrowed fact, written by a closure that has its address; over such a field | the review of the pull request (CodeRabbit); the second was refused already |

They are `a_ref_made_by_a_callee_out_of_an_arena_of_its_caller_is_still_refused` in `tests/executable_gate.rs`. What a closure keeps and may write is in two tests of its own: `a_closure_that_wrote_its_environment_is_not_judged_by_what_it_captured`, and five ways in `an_arena_ref_a_closure_keeps_is_unknown_even_if_it_was_made_from_a_ref`.

### What the reviews found in the pull request itself

Two versions of #536 were wrong, and their tests did not show it. Both faults were worse than `main`.

1. **Accepted a wrong plan.** A `NotScoped` found by an earlier read stayed with a place that was written later: a variable captured by address (found by CodeRabbit), then an `ArenaRef` made from such a `Ref` and kept by a closure (found by the next review, in five forms). `NotScoped` belongs to a *value*, so only a local that nothing else can write keeps it.
   The change only makes the verifier stricter. Where it applies the answer is the one of `main`.
2. **Refused a valid program.** `Cell<closure>` handed to a `&Cell<() -> i32>`: the type checker takes one for the other at any depth, the comparison of the flows only at the outermost. The corpus had no such program; `programs/build/closures/closure_type_argument.bork` is one (raised by CodeRabbit as a possibility).

After the second one the question was asked of the whole corpus instead of by hand. `flip.rs` makes a planner mistake at every free arena, one at a time, and `flip.py` compares the answers of two versions (`flip.txt`). It finds 14 differences for the prototype and 12 for the first version of #536. For the current one there is one, and it is right: the arena of a `Cell<Ref<Node>>`, which no `Ref<Node>` can point at.

## Where a `Ref<T>` comes from

E = establishes the invariant, P = preserves it. Before #530 nothing established it.

| operation | source of the value | check before | E / P | added |
|---|---|---|---|---|
| `Create`, adaptive | an object | Conf, the flag against the slot | **E** | the target: I5' error, `adap_open`, or the contract; the object has the type of the target |
| `Rehome`, adaptive | an `ArenaRef` | Conf, the flag | **E** | the same, from the tracked target of the `ArenaRef` |
| `Rehome`, adaptive | a `Ref` | Conf, the flag | P | the target type is the same |
| `Rehome`, plain | a `Ref` | Conf, the flag | makes an `ArenaRef` | it keeps the target set. `NotScoped` holds for that value in a local, not for a field or a closure that takes it |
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
| the tests on `main` before #530 | what must be refused is refused there too; the other new tests of `tests/executable_gate.rs` fail there |
| the program of the issue | word for word, without `Other`, and with `Other` after the assignment: built and run with both runtimes, the debug one under the lease audit (`the_program_of_issue_530_builds_and_runs`) |
| the programs | `matrix.py`, `matrix.txt`: release and debug runtime with the lease audit, off, tracing, rc, rc-hybrid, each also EAGER. The audit finds nothing and nothing is left |
| the corpus | `compare.py`, `compare.txt`, `compare.tsv`: the loaded sections of the executables, linked with one runtime archive |
| planner mistakes | `flip.rs`, `flip.py`, `flip.txt`, with the programs of `holes/` |
| the mutations | `mutate.py`, `mutations.txt`. The runs before the last found three things. One mutation nothing caught was a hole in the proof (`placed`). One was a second check of closures that capture by address, which nothing needs; it is gone. One was a missing test: a handle that waits as an argument while a block with a scoped arena runs |
| the work | `src/mir/lease/scale_tests.rs`, `work.txt`: see "Cost" |

The text of the LLVM IR cannot be compared: for 168 programs the compiler of `main` writes another text on every run, with the same machine code.

## Cost

### What was wrong

To drop the premise of a recursive component, Phases B and C walked the whole map of contracts: `adapts.retain(|m, _| !scc.contains(m))`. With `c` components that drop it and `k` contracts already there that is `c * k` entries. Now each member is removed by name. The map is a type of its own (`Contracts`) with `get`, `insert` and `remove`,
so there is no way to write such a walk outside of it.

The second waste: Phase C analysed a component that adapts twice more although it knew nothing Phase B had not known. It keeps the result now. The condition is that of every other reuse (the same summaries of all callees, no field read that depends on more, no closure call), plus: Phase B had dropped the premise. The analysis is a function
of the body and of those summaries, so it would have the same result; trying the premise first would fail as it did in Phase B.

| 12,000 bodies | entries looked at, before | now | analyses, before | now |
|---|---|---|---|---|
| 6000 bodies that do not adapt, then 6000 components that call one each | 72,210,000 | 210,000 | 30,000 | 30,000 |
| 12,000 components of one member | 108,000 | 108,000 | 48,000 | 24,000 |
| 6000 of two, 4000 of three | 108,000 | 108,000 | 48,000 | 24,000 |

Only the first shape shows the walk. In the others the components leave no contract behind, so the map stays small. (The entries "before" are those of the walks with the reuse of today; the analyses "before" follow from the counts for 1200 bodies.)

### The audit

`n` bodies, `s` statements, `p` parameters of a body. "New" is what #530 added.

| where | unit, and how often | cost of one | in all | new? |
|---|---|---|---|---|
| Phase B | a body, once; twice in a component that drops its premise | the lease pass over it | at most `2n` analyses | the second one is |
| Phase C | a body Phase B does not settle, once; twice as above | the same | at most `2n` | the second one is, and the analysis of a body with a closure call that seemed to adapt |
| the rebuild after a body that is refused | all of Phase C again | | at most `2n` | no; the program is refused then |
| a premise set or dropped | a member | `log n` | `n log n` | yes. The drop was `n` for a component |
| a contract | a body | at most `p + 1` entries | the size of the result | yes |
| `call_adapts` | a call | `p + log n` | | yes |
| `BufEffects::total` | a block | `p + 1` | | the entries of `adapts` are |
| `closures_keep` | the program, once | every statement once | `s` | yes |
| `sigs` | a body, once; copied once or twice | `p` | | yes |
| `check_flows` | a flow, once per verification | 1 if the types are one; a walk of the type only if they differ, or for the result of arithmetic (one type) | `s` | yes |
| `may_hold` in the lease pass | a call, a capture | the size of the type | calls times types | no |
| `placed`, `adap_open` in the state | a block, at every visit | the number of objects in locals | blocks times locals, as for `f`, `pv` and the other facts | the share of these two is |
| `field_effects` | a body, a call | the number of fields it may write, with its callees | quadratic in a chain in which each body writes a field of its own | no: #537 |
| the front end for one long function | | | more than linear | no: #537 |

Not every result is linear in the program: the state of a block has the size of what is known there, and `field_effects` can have `n` entries for each of `n` bodies. What #530 adds has a fixed size for each parameter, and is not walked again.

### Counted

`scale_tests.rs` counts analyses, statements stepped over, members taken up, components analysed again, operations on contracts and the entries they look at, flows, and types looked into. The shapes: a chain; one component that does not adapt, and one that does; many of one, two and three members; components in a DAG; components after many bodies that do not adapt;
many calls of one function; a large type; a long function. 12, 120 and 1200 bodies in every run of the tests, 12,000 with `--ignored`. From 1200 to 12,000 every count grows by ten. The counters are not in the compiler (`count!`).

### Measured

`cost.rs`, `cost.tsv`: the optimized compiler, medians of 9 in ms, the 2nd and the 8th in the file.

| input | `Summaries::of`: `ce23a72` | first version of #536 | now | verification: `ce23a72` | now |
|---|---|---|---|---|---|
| 80 programs of the corpus, 391 bodies | 74.8 | 75.7 | 74.8 | 83.7 | 84.1 |
| a chain of 4000 | 127 | 132 | 130 | 115 | 118 |
| 4000 components of one member that adapt | 131 | 461 | 238 | 229 | 240 |
| 2000 of two members | 131 | 466 | 238 | 229 | 238 |
| 2000 that do not adapt, then 2000 components | 164 | 330 | 304 | 165 | 171 |
| 2000 additions | 2.45 | 2.44 | 2.48 | 5.38 | 5.52 |
| 1200 stores of references | 5.39 | 5.81 | 5.60 | 11.0 | 11.5 |
| a type of 200 classes, 200 calls | 25.3 | 26.0 | 26.4 | 20.3 | 21.4 |

- The front end takes the same time in all three. Peak memory: at most 3 MB more (4000 bodies: 54 and 55 MB; 39 and 42 MB for the chain).
- `bork build` of 79 programs, CPU time without the linker: 9.21 s, 9.17 s and 9.19 s, medians of 4; the runs of one version differ by up to 0.8 s. Peak memory 68 MB in all three. The third is of 7bfa299, before the last corrections, which change no machine code.
- **What stays:** a recursive function that makes a `Ref` out of what it is given is analysed twice in Phase B, because the first result rests on a premise that turned out wrong, and twice in Phase C if it calls something Phase B knew less about. That is the factor of about 2 above. On the corpus the difference is inside the scatter of the runs; in graphs made only of calls, references or large types it is up to 6%.
- The first measurement (3.63 s against 3.53 s, with a compiler that was not optimized) could not decide anything and is withdrawn.

## Status

| | |
|---|---|
| PASS | the tests of the MIR, the gate, the lease pass and the LLVM generator; the 20 programs that must be refused; the program of the issue; matrix; corpus; planner mistakes; 70 mutations; the bounds on the work |
| FAIL | none |
| UNRESOLVED | none for #530. Older: #537 |
| NOT_RUN | benchmarks of the runtime (#503): no program that was accepted before has other machine code |
