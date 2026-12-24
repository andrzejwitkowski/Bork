# #526, M1a: a conversion store without its rehome is equivalent

Line numbers: cd74967. `O` owner of the slot, `T` target, `X` arena of the old value, `t1` the clone or move of the local, `t2` the result of the rehome.

```
today:  t1 | [create t2] [release t1] | store: [create slot lease] [write] [release old value] [release t2]
new:    t1 |                            store: [create slot lease] [write] [release old value] [release t1]
```

**Claim.** Under the premises of the plan (section 3, M1a): in every run in which today's sequence does not abort, both leave the same handle in the slot, the same arenas alive, the same candidates, generation, gate, D, bounds and hint, and the program can see no difference. The new one raises one E1 event less if the slot takes a counted lease after the gate, and no other.

The reference is today's run. `store` asserts that `O` and `T` are Alive (`arena.rs:2294`, `2304`) after today has already released `t1`.

## Lemmas

**L1. No ancestor of any arena is a free dynamic one.** `bork_arena_push` and `push_child` make Lexical arenas, `create_dynamic` gives a free one the domain root for a parent and asserts that the parent of a scoped one is Lexical (`arena.rs:2375-2409`). The parent a region passes to `push_child` is the enclosing region's arena or `caller_parent` (`lower.rs:1344`), and every call passes `Current` for it (`build/expr.rs:241`, `308`), which is again a region's arena or `caller_parent` (`lower.rs:1024`, `978`).
The same holds for `home(x)` if `x` is a named reference local of this body (`Var` or `Val`): it is the arena of the region that declares `x` (`ref_homes`, `lower.rs:196`, `1030`). Captures of a closure have the home of somebody else (`capture_homes`, `lower.rs:946`, `956`), which may be any arena, but they are `Arg` and not `Var` or `Val`.

**L2. The kind in the slot.** The class is adaptive, so `T` is `DynamicFree` or both sequences abort at their first classification (`check_adaptive_target`, `arena.rs:2688`). `Borrow` needs `T` to be an ancestor of `O`: impossible by L1. `kind_by_age(.., true)` has no `Weak` (`arena.rs:2667`). So the slot gets `Arena` if `O = T`, else `Strong` or `Back`, both counted; or `None`. It depends on `O`, `T` and the class only, not on `t1`: today's second classification gives what the first gave.

**L3. The kind of `t1`.** Its source is a named local, no parameter and no capture, and each of its definitions is `none`, or made its handle for `current`, a region or the home of such a local: a lexical arena by L1 (premise 6). It has it with the plain class, since `t1` is an `ArenaRef`. `Arena` needs `T` to be that lexical arena, `Borrow` needs it to be an ancestor of it: both impossible, `T` is free dynamic. `Back` is made by the adaptive class only. A clone and a move keep the kind (`refs.rs:170`, `209`). So `t1` is `Strong`, `Weak` or `None`.

**L4. No code of the program runs inside the sequence.** The language has no destructors (RFC 0008, non-goals). What a dying arena runs is the glue of its registry: slots, buffers and roots in the runtime (`refs.rs:136`), and generated enum glue, which calls `bork_ref_drop` on fields of the dying object itself (`glue.rs:28-90`). Codegen never registers an `Opaque` entry. All of it releases leases and nothing else: it does not read a count, does not touch the slot of a live `O`, nor `t1` or `t2`, which are stack slots. The cascade ends before the release that began it returns (`drain_to_quiescence`, `arena.rs:1946`). There is no safepoint in it, and a poll would be turned away.

**L5. The pin.** If `t1` is `Weak`, `rehome_in` takes a strong lease for the time of the classification (`refs.rs:247`). It fails exactly if `T` is not Alive. Both sequences are adjacent statements and the classification comes first in both, so nothing can happen to `T` between: it fails in both or in neither. In today's sequence the second classification sees `t2`, which is not `Weak`.

## The cases

`b`: strong leases of `T` other than those of the sequence. The premises leave seven pairs.

| `t1` | slot | count of `T` while `X` goes: today, new | E1 on `T`: today | new | who keeps `T` |
|---|---|---|---|---|---|
| Strong | Strong, Back | b+2, b+2 | `t1`, `t2` | `t1` | slot |
| Strong | Arena | b, b+1 | `t1` | `t1` | `b`: `T = O` was Alive after today's release of `t1` |
| Weak, alive | Strong, Back | b+2, b+1 | pin, `t2` | pin | slot |
| Weak, alive | Arena | b, b | pin | pin | `b` |
| Weak, expired | None | - | none | none | - |
| None | None | - | none | none | - |

**The slot.** `rehome` changes neither `control` nor `object`; by L2 the kind is the same. Written before the old value is released in both.

**Lifetimes.** At the end the count of `T` is the same in every row: `b` plus the lease of the slot.
- First row: `t1` stands in for `t2`, so at every moment from the write to the last release `T` has exactly as many leases as today.
- Third row: one fewer during the cascade. The lease of the slot is already counted, and it can go before the end only if the cascade destroys `O`. Then `T` lives on `b` as today, or dies within the same statement as today, at the release of `t2`.
- Second row: one more during the cascade. If the cascade takes the last of `b`, `T = O` dies in it today and at the release of `t1` in the new sequence. Same statement, and by L4 nobody can tell. In a program `O` is held by an observation or a root, so this does not come up.
- `X` and all that hangs on it are released once, at the same point, with the slot already holding the new value.

**Order of destruction.** Only in the last case above does it differ, inside one statement. RFC 0008 promises no such order.

## The owner's scenarios

| scenario | answer |
|---|---|
| a counted lease becomes an uncounted one | second row. Only with `T = O` |
| `Strong` -> `Weak` | cannot happen in the adaptive class (L2). It can in the plain one, see below |
| the last strong lease | first row: moved into the slot, never zero in between. With `T = O` today's store would abort if it had been the last |
| a weak handle expires | not between the steps (L5). Expired before: `None` in both |
| after the pin | the slot's lease is counted before the pin is released, `create_in` before `release_strong_internal` in `rehome_in` |
| `Destroying` | no program code runs while an arena is destroyed (L4), and a free dynamic arena has no scoped children to wait for (L1). A `Weak` source of a target that is gone gives `None` |
| what the drop of the old value sees | the slot written, `T` and `O` as alive as today; only the count of `T` differs in rows two and three, and no glue reads it |
| reentrancy | releases queue in `PENDING` and drain in the outermost one; nothing re-enters the sequence |
| self-assignment `x.f = r`, the old value is `T` | the slot's new lease comes first; row one or three with `X = T`, whose count never reaches zero |
| the slot is the source | excluded by type: the slot is a `Ref`, `t1` an `ArenaRef`, and a field as a source fails premise 6 |
| errors | I1, I5', L0, Conf and the state of `O` and `T` are functions of `O`, `T`, their modes and the kind, checked in the first classification of both, before anything is written |

## State of the runtime

| | today | new |
|---|---|---|
| E1, candidates | each row with an event keeps one, so the same set. Order in the buffer may differ, which has no meaning (RFC 0008 §9.7) | |
| E2, E3 | registration is no part of the sequence. The gate opens at the first backward classification: of `t2` today, of the slot now. No E1 comes between | same D, same set |
| generation, `pending_since` | starts with the first event of the interval | the same interval: a row that has events keeps one |
| graph epoch | moves if `O` is dynamic and the slot counted (`judge_lease`), twice | once. It is only compared for equality |
| certificate | `note_rc` sees +1 -1 +1 -1 on `T` | +1 -1: the pair that is gone leaves the baseline where it was. `below` as today. A certificate does not survive an edge of a dynamic owner anyway |
| `internal_max`, `last_edge`, `owner_hint` | set by the lease of the slot only; `t2` is in flight and has no edge | same |
| pressure (WORK) | one decrement for each E1 | one less in rows one and three. **Accepted (D2)** |
| pending flag | from candidates, generation and pressure | same but for the pressure |
| statistics (`adaptive_backward`, `gen_events`) | | lower, telemetry only |

**When a collection comes.** With WORK = 0 every pending generation is taken at the next safepoint, because `work >= 0` always holds (`collector.rs`, `pressure`); K has no effect. So the same sets at the same safepoints. With WORK > 0 the age of a generation is the same, so the progress trigger (K) fires as today, and only the pressure may come later.

## Why each premise is there

| premise | without it |
|---|---|
| 6, source of a lexical owner | a field can hold an `Arena` handle to its own arena. Row (`Arena`, counted): E1 from `t2` today, none in the new sequence. No garbage is lost, `T` only gained a lease, but its generation does not start, and with K = 5, WORK = 1000 what dies next goes one safepoint later. Test: `a_handle_without_a_lease_would_start_its_generation_later` |
| 7, adaptive class | plain class, moved local with the last lease, newer owner: today `T` dies before the store, which writes `None`. In the new sequence the slot gets `Weak`, then `T` dies. `isNone` is true in both, but the control of `T` stays as long as the slot. Test: `the_plain_class_is_not_equivalent` |
| 1, adjacent | an allocation in between goes through `with_payload_charged`, which charges its bytes only after the gate (`backward_seen`), and may cross the pressure. Moving the opening of the gate behind it changes what is charged |
| 2-5 | the second use, the owner and the slot must mean the same thing without `t2` |

## What was checked by running

`crates/bork_runtime/src/arena/rehome_store_tests.rs`, `collector_tests.rs`; ordinary runtime and `debug-runtime` with the ledger.

- 272 cases: four sources, five owners by age (one of them the target, two lexical), four old values (none, the target itself, one held elsewhere, one that dies with a cascade that releases `T` and a third arena), gate closed and open, cloned and moved. Under `off`, `tracing`, `rc`, `rc-hybrid` and the last three with EAGER. The whole state after the assignment, after the next safepoint and after the locals are gone is equal, and the number of events differs by exactly the table above. Four cases open the gate by the assignment itself, 60 destroy arenas in it.
- Random container programs against the model and the `Full` oracle: the same chronology at 1/0, 5/0, with K alone (WORK never reached) and with EAGER. At 6/12, where both triggers fire, collections move, and every step agrees with the model.
- Loops of 30,000 assignments at 1/0, 256/64 and 4096/16384. At 256/64 a dead cycle waits 14.2 rounds on average instead of 13.5, at most 29 instead of 19; at 4096/16384 nothing changes, K decides there. Under `tracing` at 256/64 there are 957 analyses instead of 1,392.

**Not shown:** the plain class, fields and parameters as a source, locals that hold the result of a call, statements that are not adjacent. They keep today's code.
