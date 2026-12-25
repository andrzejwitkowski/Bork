# #541: a valid program stops because a reference is not cloned

    KEEP
    CAUSE: the type checker decided what a use of a reference does while the type of the name could still be unknown, and nothing decided again
    CONTRACT: what the program asks for is written down first; what it does to a reference is decided by one function when the type is final
    SHAPES: 58 programs, for `Ref` and `ArenaRef`. With the type known late, 0b99470 gets 94 of 116 wrong; with it written down, none. Now all are right, 1624 runs
    MIR: the whole MIR of the late version is that of the typed one, in 115 of 116. In the last the planner chooses another arena, as before (#548)
    VERIFIER: the MIR of the issue is refused, and 510 more bodies in which one clone or move was taken out, each for that reason and no other
    CORPUS: 820 programs: 532 with the same machine code, 285 refused with the same words, 3 expected differences (the three new programs, which 0b99470 builds wrong)
    MUTATIONS: 42 of 42 caught. The first run caught 36 of 39; the three others were gaps in the tests, closed since
    WORK: one walk of a body for its types and one for its uses, up to 10,000 uses; an instance is decided once
    ALSO: a `promote` of a `Ref` released the handle twice, whatever was known about the type (#547). The rule of the verifier refuses that MIR, so it is put right here
    NOT IN HERE: four kinds of valid programs that are refused (#548, #549, #550, #552), and a call of a late parameter that finds a global function (#551)

Compared: base 0b99470, new 197981f, one runtime archive (sha256 e997f09815c5cd90..). The contract is in RFC 0002 (§3, INV-2) and RFC 0008 §5.5, "Who gives the lease".

## The cause

`check_ident` made a read of a reference a `RefCopy` and a `move` of one a `RefMove`, and anything else a plain read or a plain `Move`. In `Cell({ r -> idOf(same(r)) })` the type of `r` is an inference variable at that moment. `settle_body` put the types in and left the uses as they were. So
`same`, which owns its parameter and releases it, got `copy _1`: a lease nobody had acquired. For type parameters `mono.rs` had a repair of its own that knew reads and not `move`.

It does not take a closure. In the shape `local` the type of a variable comes from a `push` further down, and `val y = x` lost its clone in the same way.

## The stages

| stage | type of a name | what it knew about the use | now |
|---|---|---|---|
| `check_ident` | may be an inference variable or a parameter | decided, once and for all | writes down what is asked for: a read, `move`, `promote`, `&` |
| `captures::analyze` | the same | asks only "is it moved"; `Move` and `RefMove` are one there | unchanged. Its guess about numbers is #550 |
| `settle_body` | final, or a parameter | nothing | decides (`HirExpr::settle_use`) |
| sema, escape checks before the instances | final, or a parameter | sema has its own rules on the final types; `escape` asks for `Move` and `Promote` | unchanged |
| monomorphization | final | made a read of a `T` a `RefCopy`, forgot `move` | decides, with the same function |
| closure lifting | final | makes reads for the captures; `make_closure` clones what the environment owns | unchanged |
| MIR | final | `RefCopy` is `Clone`, `RefMove` is `MoveOut`, everything else is the variable itself | unchanged |
| verifier | final | followed temporaries only; a variable handed on was not looked at | asks who gives the lease (`check_takes`) |
| LLVM | final | does what the MIR says | unchanged |

Other decisions about ownership, or that `UseKind` carries, on a type that may not be final:

| place | what it decides | result |
|---|---|---|
| `pat.rs` `bind` | whether `when` binds a payload by borrow | a type error, never a wrong program: #549 |
| `call.rs`, `captures::analyze` | whether a closure that moves a capture is `FnOnce` | a type error, never a wrong program: #550 |
| `method.rs` | `pop` or `popRef` of a `Vec` | the result has another type (`T?` or `T`), the leases are right (run with the audit) |
| `array.rs` | the use of an element | nobody reads it, the MIR asks the final type |
| `array.rs`, literals | an array of a type that is not known | refused, late and as `T` |
| `mod.rs`, `binary.rs`, `field.rs`, `assign.rs` | conversions, `?:`, `?.` | a type that is not known is a type error |
| `call.rs` `build_call` | whether a call goes through a local value (`Copy`) or to a function | a late parameter with the name of a global function calls that function: a wrong program, but not about ownership: #551 |
| methods with `this: Self` | a `move` of the receiver | only classes and enums have them, so the receiver is no reference |

## The contract

| asked for | type | what it does |
|---|---|---|
| a read | `Ref`, `ArenaRef` | `RefCopy`, the handle is cloned |
| `move`, `promote` | `Ref`, `ArenaRef` | `RefMove`, the handle is taken out of the variable |
| `&` | any | as asked for |
| anything | not a reference | as asked for |
| anything | an inference variable, a type parameter | as asked for, until the type is known |

**Deciding twice changes nothing.** `settle_use` only changes `Local`, `Shared`, `Move` and `Promote`, and only into `RefCopy` and `RefMove`, which it leaves alone. So a second call finds nothing to do, whatever the first one did, and it makes no operation itself: the MIR has one `Clone` for one `RefCopy`.
`a_use_is_decided_once_and_only_for_a_reference` is the whole table, once and twice, for ten types.

**`promote` is a move (#547).** `docs/memory-model.md` says so: it relocates into the arena of an outer variable and "then invalidate[s] the source (move semantics)", and RFC 0006 §3 calls it a plain transfer for handles. For a reference the relocation is the `Store` into that
variable. `check_ident` left `Promote` as it was for every type, so the variable itself was stored, and released again when its region ended: with 0b99470 the program stops, except when the reference is `None`. The new rule of the verifier refuses that MIR. Left alone, this change would have turned
the program with `None`, which worked, into an internal error. Now the MIR of `outer = promote r` is that of `outer = move r` (`a_promote_of_a_reference_is_a_move`), and `promote_of_a_reference.bork` runs in the 14 configurations of `../530/matrix.py`. For a written `ArenaRef` sema refuses `promote`, as before; a `T` that is an `ArenaRef` may be promoted. That difference is #554.

**Nothing is left undecided.** After `settle_body` no body has an inference variable (`report_uninferred` makes it an error), after the monomorphization none has a type parameter. Should a use slip through all the same, the verifier refuses its MIR before LLVM; it does not fall back to a copy.

**An instance does not depend on another one**, since each is decided on its own copy of the body: `an_instance_does_not_depend_on_the_others`.

## The shapes

`tests/fixtures/late_types.txt` has each program once, with the two ways to say the type. `tests/late_types.rs` asks of every one, for `Ref` and `ArenaRef`:

1. The MIR of the late version is that of the typed version: every statement of every function, without the type arguments in names.
2. The program's own functions have as many `ref_clone` and `ref_move_out` as the fixture says. The numbers are of the typed version **built by 0b99470**. The first question alone would not see a mistake in `settle_use`, which decides for both versions.
3. It runs with its exit code on the release and the debug runtime, with the collector off, tracing, rc and rc-hybrid, the last three also EAGER. The debug runs have the lease audit: no violation and nothing outstanding at the end.

`shapes.tsv` is what the two compilers make of them. On 0b99470 every late shape fails that copies or moves in a closure or through `local`, and every generic one that moves; borrows and generic copies were right.

## The verifier

An operation that takes a lease over gets it from a `Ref` temporary (RFC 0008 §5.5). `the_verifier_refuses_a_reference_handed_on_without_a_lease_of_its_own` takes the right MIR of every shape, removes one `Clone` or `MoveOut`, and gives the variable itself to what used the temporary. All 510 are refused, and every
message is the new one. By who took the lease: 268 calls, 114 drops, 44 stores, 30 rehomes, 22 assignments, 18 slot stores, 8 closures, 4 counts, 2 comparisons. A temporary that is copied into a call and released afterwards is refused as well, and a field copied into a field.

The rule was written first and run on the compiler without the fix. Of the shapes it refused exactly those that stopped in the runtime, and it changed nothing in the corpus. It also refused one valid program that neither has, the `promote` of a `None` above.
Four older tests have MIR made by hand that breaks the rule. Two now make it as the builder does (`d2_a_call_result_aliasing_its_own_argument_..`, `a_projected_ref_field_is_possibly_scoped_..`) and ask what they asked; for the two about the types of flows, those messages come first.

What it does not say: it does not ask which operation made the temporary (the payload that a `Match` binds is no temporary with a lease, and the older rule refuses it, #552), and nothing about references inside an enum, an array or a closure that is copied or moved as a whole. #533, #540, #542, #543, #544 and #546 are as open as before.

## The work

| | up to | result |
|---|---|---|
| uses in one function, known or late; calls of one instance; numbers only | 10,000 | every expression visited twice (types, uses) and asked about once |
| instances of one function, closures | 1000 | the same; an instance is asked about once |
| closures in closures | 12 deep | the same |
| operands the verifier looks at | 10,000 statements | one each |

The 10,000 go through the type checker and the check of the instances, or are put into a finished body: the analyses after that need too much memory for them, with and without this change. A function with 500, 1000 and 2000 uses of a reference takes 311, 1048 and 3968 MiB with
both compilers (`memory.txt`). That is #537. The whole compiler visits an expression 9 to 13 times whatever the size; this change is one of them.

## The machine

`scripts/guarded.sh` ran every heavy job here; only single small programs were built without it. `scripts/test_guarded.sh` checks it: 37 of 37. It stopped one job for real, a scale test with 10,000 lines that wanted more than 6 GiB (exit 137); nothing else on the machine was touched. No job was BLOCKED. The peak it prints counts the page cache, so a job that writes much shows the cap.

## What was run

| | state | on |
|---|---|---|
| shapes, corpus, mutations, `--lib` | PASS | 197981f |
| `late_types`, `adaptive_refs`, `adaptive_analyses`, `adaptive_shapes`, `adaptive_publication`, `executable_gate`, `executable_gate_emission`, `mir_build`, `mir_escape`, `mir_plan`, `clone_ownership`, `generic_ownership`, `build`, the 8 golden targets, `programs` (check, partition) | PASS | 197981f |
| `adaptive_mutations`, `adaptive_storage_calls`, `arrays`, `gate_lowering_agreement`, `generated_safepoint`, `layout`, `mir_borrows`, `node_ids`, `parser`, `peel_agreement`, `restriction_sites`, `result_origin`, `safe_ref_managed_field`, `safepoint_gate`, `store_registration`, `trigger_safepoint` | PASS | 628e199 |
| `debug_build`, `adaptive_timing` | PASS | 628e199 |
| all of `programs` (13 tests: build, debug build, tracing, eager, lease audit, equivalence) | PASS | 0d0929c |
| `pgo_profile`, `pgo_qualification`, the build without features, `bork_runtime` | NOT_RUN here | CI |
| the speed of programs | NOT_RUN | #503 |

After 0d0929c the verifier got one more place to look at and `promote` was put right. The corpus comparison on 197981f says that no program of the corpus has other machine code for it; CI runs all of it again.

## Files

`shapes.py`, `shapes.tsv`: the shapes, both compilers. `compare.py`, `compare.tsv`, `compare.txt`: the corpus. `mutate.py`, `mutations.txt`: the mutations, with the tests that caught them. `memory.txt`: memory and time of long functions.
No measurement of the speed of programs: no program that was built right has other machine code. That is left to #503.
