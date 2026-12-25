# #530: a valid program refused because of an unrelated scoped object

    KEEP
    CONTRACT: proven for what it says, references a body makes and types that flow. The type alone was not enough: 20 programs that must stay refused, each now a test. Ways around it that are older: #533, #540, #542, #543, #544, #546
    PLANNER MISTAKES: each of 437 free arenas of 548 programs made scoped in turn. Against `ce23a72` 8 are refused that were accepted, and the runtime stops at each of them; 6 are accepted that were refused, and the runtime runs each of them clean
    SHAPES: 1846 generated programs. No program or right plan that `ce23a72` accepts is refused, and a wrong plan is accepted only where `ce23a72` accepts it without a `Ref` in it (18 of 520). 138 right plans that #536 accepted without a proof are refused again, #545
    PROGRAMS: the 8 refused shapes of the issue and more, in four programs, build and run in 14 configurations each: 56 runs, 0 FAIL
    CORPUS: 817 programs, 528 with the same machine code, 285 refused with the same words, 4 expected differences (the new programs that `ce23a72` refuses)
    MUTATIONS: 120 of 120 caught: 104 of the compiler, two of them the full walks over the contracts, and 16 of the tool that compares two versions
    WORK: grows with the bodies in 8 shapes of call graphs up to 12,000 bodies, and with the pairs of types that differ. Before: 72 million entries of contracts looked at in one of them, now 210,000
    TIME: no difference for `bork build`; 0 to 5% more for the analyses of the MIR alone on the corpus, up to 8% on inputs made for it, and up to twice for the contracts of recursive functions that convert references
    NOT IN HERE: an `ArenaRef` field converted beside a scoped object is still refused, #532 (D2). Found on the way: #533, #534, #535, #537, #540, #541, #542, #543, #544, #545, #546, and #539, which is corrected here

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

### What #536 got wrong, and #538 corrects

#536 was merged (7b375cf) with two faults that `ce23a72` does not have, and its tests did not show them.

1. **Accepted a wrong plan.** A `NotScoped` found by an earlier read stayed with a place that was written later: a variable captured by address (found by CodeRabbit, corrected before the merge), then an `ArenaRef` made from such a `Ref` and kept by a closure (five forms, corrected in #538).
   Then an object that a callee made, written after the call (found by `search.py`, three forms, corrected in #538).
   `NotScoped` belongs to a *value*, so only a local that nothing else can write keeps it. The change only makes the verifier stricter; where it applies the answer is the one of `ce23a72`.
2. **Refused a valid program.** `Cell<closure>` handed to a `&Cell<() -> i32>`: the type checker takes one for the other at any depth, the comparison of the flows only at the outermost. The corpus had no such program; now there are two, `closures/closure_type_argument.bork` and `adaptive_refs/closure_type_argument_flows.bork`.

The first version of that second correction was too weak in turn: it compared the signatures of two callables and left out their kind, the flag of a borrow inside a type, and which closure it was. CodeRabbit found the first two. No program was compiled wrongly by it, since the type checker had refused what it let pass, but a verifier is there for the case in which that is not so.
The first version of the first correction was too strict in turn: it took what any closure of a callee keeps for unknown, also if that is only a `Ref`. CodeRabbit named the case and could not settle it; `adaptive_refs/closure_of_a_callee_keeps_a_ref.bork` is a valid program that it refused. Now it is unknown only if the callee, or something it calls, makes a closure that may hold an `ArenaRef`.

The relation of the types is the one of the unifier, written down in RFC 0008 §17.1 "Compatible types", and compared with it by a test.

## Which types fit each other

`compatible` in `verify.rs`. All constructors of `TyData`:

| constructor | may MIR hold it | fits | must not be lost | looks inside |
|---|---|---|---|---|
| `Prim`, `String` | yes | itself | | |
| `Class`, `Enum` | yes | the same definition | the definition, the arguments | arguments |
| `Array` | yes | the same length | the length | element |
| `Func` | yes | the same kind | the kind, the number of parameters | parameters, result |
| `Func` and `Closure` | yes | the kind of the function is at least as permissive | the kind of the closure, the number of parameters | parameters, result |
| `Closure` | yes | the same expression | which expression it is, the captures | captures, parameters, result |
| `Ref` (`&T`, `&rw T`) | yes | the same flag | the flag | the type borrowed |
| `ArenaRef` | yes | `ArenaRef` | that it is not a `Ref` | the target |
| `AdapRef` (`Ref<T>`) | yes | `Ref` | that it is not an `ArenaRef` | the target |
| `Param`, `Projection`, `Infer` | no, monomorphization removes them | itself only | | |
| `Error` | no, nothing is built then | itself only; the unifier lets it pass | | |

- **Who else has an opinion, and what it is used for.** The unifier is the reference. `closure_kind` is the one table of kinds, read by both. `func_sig` gives the signature of a callable to `check_flows`, for the arguments and the result of a `CallClosure`; it drops the kind, and that is right there, because the call asks nothing about it. `deref_ty` takes one borrow off, at the outermost level of a flow only.
  The monomorphization makes an instance from the types of the call, so a callee sees either the closure or the function type; the values are the same.
- **Why a closure may be read as a function.** Both are one pointer to an environment that begins with its code and its copy glue. Nothing in the compiled program looks at captures through the static type: only the body of the closure and its glue do. So `Cell<closure>` and `Cell<() -> i32>` have one layout too.
- **One object, two class names (#539).** The verifier keeps facts about fields by class instance. What a callee wrote into a `P<() -> i32>` did not reach the facts about the same object as a `P<closure>`, and a wrong plan was accepted (`holes/two_views.bork`; the runtime stops there). `ce23a72` has this gap. 7b375cf did not show it, only because it refused every such call, the valid ones too, so accepting them again would have opened it again.
  Now instances that some flow of the program takes for each other share a name for those facts (`verify::views`, from the flows `check_flows` compares, and from what such classes hold in one field). The key is a type of its own (`ClassKey`), so a plain name does not compile where a key is wanted.
  Two versions before this were too coarse. The second named every such instance by the signature of its callable, and joined two groups that never meet. The first made one class of *all* instances with a callable. That refused valid programs that `ce23a72` and 7b375cf accept, and the corpus did not show it; `closures/objects_with_different_callables.bork` is one, in the corpus now.
- **It is not an equality.** `Cell<() -> i32>` may be assigned to a variable that was given a `Cell<closure>` (`closure_type_argument_flows.bork` does), so it is symmetric. Two closures fit the function type and not each other, so it is not transitive.
- **Tests.** `the_flows_compare_types_as_the_type_checker_does`: more than 50,000 pairs, alone and inside every constructor, both ways, against the unifier. A new constructor of `TyData` does not compile there until somebody has decided about it. `a_flow_between_types_that_differ_inside_is_refused`: 26 pairs that differ in one thing or fit on purpose, alone, as a type argument and three levels down,
  in an assignment, a call and a capture, with the words of the error.
- **Work.** A pair that is one type costs one comparison. Another is looked into once for each body (`Verifier::agreed`), without recursion. Two types 10,000 levels deep that differ at the bottom: 10,001 pairs, also if every level uses the one below three times (3^10,000 ways down); 1000 flows of one such pair: the same number once. A pair that does not fit is not remembered.
  Bodies do not share what they found, so a pair costs again in the next body. The unifier and the names of instances have no such memory. They are older than #530, and a program with such types meets them first.

## What `NotScoped` is allowed to say

It is about a value: "no scoped arena of this body". Every place that keeps it, asked again for #538:

| place | what may write it later | what happens |
|---|---|---|
| a local of the body's own (`refs`) | only a statement that sets the fact anew | kept |
| a parameter | the caller cannot during the call, but the variable may be a borrow of a place that is written | unknown once the state is open |
| a local a closure captured by address | the closure, at any call | unknown once the state is open (#533 for facts other than this one) |
| a capture of a closure, `caps`, `fcaps` | the closure itself, if it is not `Fn` | an `ArenaRef` is unknown from the start, unless an `Fn` closure takes the variable by value; a `Ref` once the state is open |
| an object field, `frefs`, also of an object in a closure | a callee, another name of the object | the same |
| what a callee's closure or object captured (`call_cap_target`, `call_obj_caps`) | as above | unknown from the start if the callee or anything it calls makes a closure that may hold an `ArenaRef` (`captures_refs_only`), or if the object may hold one itself, also without a closure: what it holds is a snapshot of the call; else as for a `Ref` here |
| an element, a payload, a `match` binding | anything | no fact is kept; narrowed by the type, only while the state is closed |
| the result of a call | | a snapshot, narrowed the same way |
| a copy, a move | | the fact goes with the value |
| a live temporary, an observation | | a snapshot of the target at that moment |
| a join | | the union; the state is open if it is on one path |

An `ArenaRef` made from a `Ref` has the fact as a value in a local, and an object that only holds an `ArenaRef` may still leave the body with it (#540, older).

## The shapes, one by one

After each review had found one more shape, `search.py` writes them all: a reference made from a `Ref`, held in one of 11 ways (a variable, an object, an object of a callee, an object in an object, an enum, a `Vec`, an array, ..), written again in one of 7 ways or not at all, and taken out of the block by one of 11 routes.
`search.rs` asks a version about each program as it is, and with the arena of `n` made scoped. If the holder was written with a reference to `n`, the edited plan is wrong and has to be refused. A control group has no `Ref` in it, so #530 has no part in the answers. `search.txt` is the result, `search.py table` fails if a rule is broken:

- In the control group the three versions give the same answers. They accept 73 wrong plans of 212: older gaps, #533, #540 and #544.
- No program and no right plan that `ce23a72` accepts is refused.
- A wrong plan is accepted only if `ce23a72` accepts the same shape in the control group: 18 of 520, `ArenaRef<H>` whose object is written (#540) and a `Vec` that a closure writes (#533). 7b375cf accepts 38 more, and those have no such excuse: they are what this version corrects.
- **The price:** 138 right plans that 7b375cf accepts are refused, as `ce23a72` refuses them. In all of them the reference lies in an object with an `ArenaRef` field. 7b375cf accepted them on a fact that does not hold there. To have them back takes a second invariant, #545. No program of the corpus is one.

## Planner mistakes in the whole corpus

`flip.rs` makes every free arena of every program scoped, one at a time, and asks the verifier again. `flip.py` compares two versions; a difference that is not in the list of expected ones, with a reason, is an error, and so is a file with a case twice, missing or unreadable (`test_flip.py`). It compares what two verifiers say and proves nothing about either.
So `flip_run.rs` asks somebody else: it compiles every edited program a version accepts and runs it with the debug runtime, which checks I5' and Conf when a handle is made and audits all leases, under three collectors. "Clean" is one run under each of them; it is evidence and no proof. The edited arena has to be made under every collector, or the row is not called clean.

548 programs: none stops before its MIR, 362 have no free arena, 186 have 437. Of the 437:

| version | accepts | clean when run | the runtime stops |
|---|---|---|---|
| `ce23a72`, before #530 | 57 | 40 | 17: 8 `Ref`s into a scoped arena, 1 of #543, 8 of #542 |
| the prototype that trusts the type | 68 | 54 | 14: 5 `Ref`s into a scoped arena, 1 of #543, 8 of #542 |
| f1411ce, the first version of #536 | 62 | 52 | 10: 1, 1 of #543, 8 of #542 |
| 7b375cf, #536 as merged | 61 | 52 | 9: 1 of #543, 8 of #542 |
| this one | 55 | 46 | 9: 1 of #543, 8 of #542 |

- **Against `ce23a72`** (`flip-ce23a72.txt`): 8 accepted before are refused, and they are the 8 at which the runtime stops besides #542 and #543. 6 refused before are accepted and run clean; in five of them the edited arena is that of a `Cell`, in one that of an object that is moved into a closure and never referenced. 4 programs that `ce23a72` refuses unedited are accepted: that is what #530 is about.
  `ce23a72` refuses `Cell<Ref<Node>>` for the reason of the issue: "a `Ref` that may point into" the arena of the `Cell`. `holes/cell.bork` is that case alone.
- **Against 7b375cf** (`flip-7b375cf.txt`): 10 more are refused, all in the programs of the closures that keep an `ArenaRef`. The run says nothing about them, because the reference they store in the end is `None`; the argument is in the tests. The verdict is again that of `ce23a72`. No program of the corpus that `ce23a72` or 7b375cf accepts unedited is refused.
- **What nobody finds**: the 8 of #542, a promoted closure that owns an object, and the one of #543, a write through an `ArenaRef` that another object holds. `ce23a72` accepts them as well.
- The first run said 385 arenas and is kept as `flip-first-run.txt`. It named programs by their file name; 32 arenas were lost. `flip.rs` with that mistake put back is refused by `flip.py`.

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
| planner mistakes | `flip.rs`, `flip.py`, `flip_run.rs`, `flip-*.expected`, `flip-*.txt`, `flip_run.txt`, with the programs of `holes/`; the tool has its own tests, `test_flip.py` |
| the mutations | `mutate.py`, `mutations.txt`. The runs before the last found three things. One mutation nothing caught was a hole in the proof (`placed`). One was a second check of closures that capture by address, which nothing needs; it is gone. One was a missing test: a handle that waits as an argument while a block with a scoped arena runs |
| the shapes | `search.py`, `search.rs`, `search.txt` |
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
| `captures_refs_only` | a body, once; a closure in it, once | every statement; the size of the types a closure captures | `s`, and closures times types | yes |
| `views` | a flow of the program, once in `Summaries::of` | as for `check_flows`; the fields of two classes that meet | `s`, and the pairs of types | yes |
| `compatible` | a pair of types that are not one, once for a body if the types fit; a comparison that fails is an error and not remembered | 1 | the pairs of types inside the types that meet | yes |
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
- **What stays:** a recursive function that makes a `Ref` out of what it is given is analysed twice in Phase B, because the first result rests on a premise that turned out wrong, and twice in Phase C if it calls something Phase B knew less about. That is the factor of about 2 above. On the corpus the difference is inside the scatter of the runs; in graphs made only of calls, references or large types it is up to 8%.
- Measured again on the code of #538, beside `ce23a72` in one session ("again" in the file). `Summaries::of`: the corpus 75.7 and 77.0, a chain of 4000 129 and 136, 4000 components that adapt 130 and 249. Verification: the corpus 85.3 and 85.6, the chain 115 and 119, 1200 stores 11.4 and 12.4, the type of 200 classes 22.2 and 22.2. Over all sessions 0 to 5% on the corpus, which is up to 4 ms for 80 programs, and up to 8% elsewhere, apart from the components that adapt (1.9 times).
- The first measurement (3.63 s against 3.53 s, with a compiler that was not optimized) could not decide anything and is withdrawn.

## Status

| | |
|---|---|
| PASS | the tests of the MIR, the gate, the lease pass and the LLVM generator; the 20 programs that must be refused; the program of the issue; matrix; corpus; planner mistakes, asked and run; the mutations; the bounds on the work |
| FAIL | none |
| UNRESOLVED | none for #530. Valid programs refused again as before #530: #545. Older, and wrong plans the verifier accepts: #533, #540, #542, #543, #544, #546. Older, others: #537, and #541, a valid program that aborts |
| NOT_RUN | benchmarks of the runtime (#503): no program that was accepted before has other machine code |
