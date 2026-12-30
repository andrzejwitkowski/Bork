# RFC 0008: Adaptive references (`Ref<T>`) and arena-level cycle collection

- **Status:** Accepted (2026-12-02, #380). Audits A4, A6, A7, A8 are gates verified in the implementation issues (§17).
- **Date:** 2026-12-01
- **Issues:** #106–#125 (mapping in §14; issue contents require verification)
- **Builds on:** [RFC 0002](0002-ownership-typeck-contract.md) (ownership), [RFC 0003](0003-borrows-regions-generics.md) (regions, borrows), [RFC 0006](0006-mir.md) (MIR), [docs/references.md](../references.md) (`ArenaRef<T>`), [docs/arena-allocation.md](../arena-allocation.md).
- **Number:** 0005 is reserved by RFC 0004 (returned borrows).
- **Implementation gate:** steps M3+ wait for Type System Project #8. Steps M0–M2 and M8 are independent of it (§12).

Conventions:

- **MUST**, **MUST NOT** and **SHOULD** denote normative requirements.
- Blocks marked **[AUDIT]** require confirmation against code or tests before the status changes to *Accepted*.
- Sections 3–4 are the **normative language semantics**. Sections 5–11 describe the **formal model and implementation**. The implementation may change as long as it preserves §3–§5.

---

## 1. Motivation

`ArenaRef<T>` in Bork is a managed handle to a `class` object. The runtime classifies each handle based on the relationship between the source arena and the target arena. An edge to a younger arena is `Strong`, and an edge to an older arena is `Weak`. `Strong` edges between different arenas always lead from the smaller `arena_id` to the larger, so arena-level reference counting never meets a cycle and needs no collector.

The price is that **a younger object cannot keep an older one alive**:

```bork
class Node {
    id: i32
    parent: ArenaRef<Node>   // child → parent: Weak (child is younger)
    child: ArenaRef<Node>    // parent → child: Strong
}

fun main(): i32 {
    var saved: ArenaRef<Node> = None
    {
        val parent = Node(1, None, None)
        val child = Node(2, parent, None)
        parent.child = child
        saved = child               // child outlives the block
    }
    // parent lost its only strong root; child.parent has expired
    if val c = saved {
        if val p = c.parent { return p.id }   // will not execute
    }
    return 0
}
```

`Ref<T>` makes it possible to express the relation "as long as the holder is reachable, the target is reachable too", even when the holder is younger than the target:

```bork
class Node {
    id: i32
    parent: Ref<Node>   // child → parent: counted backwards as well
    child: ArenaRef<Node>
}
// the same main(): returns 1 — parent is alive, because it is reachable through saved → child → parent
```

This is how cycles (`parent → child → parent`) arise. When such a whole cycle stops being reachable, it MUST be reclaimed, and RC alone will not do it. The RFC defines:

1. the semantics of `Ref`;
2. a model of counted dependencies that extends the existing arena-level RC;
3. two interchangeable cycle-collection policies operating at the arena level, selected at program start;
4. safety, completeness and progress conditions;
5. changes in the runtime, MIR and planner, and a rollout plan.

### 1.1 Goals

- G1. Bork remains an arena-based language. There is no global GC covering all objects.
- G2. `Ref` is optional. A program without `Ref` does not require cycle collection (§7.2).
- G3. Stable object addresses. An object never changes its physical address.
- G4. Interchangeable cycle-collection policies selected at startup (`BORK_ADAPTIVE_GC`), the same binary.
- G5. No premature destruction of a reachable object in any policy.
- G6. Limiting fragmentation of small dynamic arenas.
- G7. Isolated memory domains per thread.

### 1.2 Non-goals (MVP)

- Physical relocation, compaction, evacuation.
- A concurrent or incremental collector.
- Sharing `ArenaRef`/`Ref` between threads.
- Static cycle analysis (type SCCs or allocation groups).
- User-defined destructors and resources requiring a deterministic `close`.

---

## 2. Existing state (reference point)

All references are to `main` @ `a3a2d39`.

| Element | Location | Fact relevant to the RFC |
|---|---|---|
| `RefHandle { control, object, kind }` | `crates/bork_runtime/src/refs.rs` | `control` is an `ArenaId` token (not a pointer), `object` is a stable address |
| `RefKind { None, Arena, Borrow, Strong, Weak }` | `arena.rs` | `repr(u8)` |
| `classify_internal` | `arena.rs` | `src == tgt` → Arena; target is an ancestor → Borrow; `src.id < tgt.id` → Strong; otherwise Weak |
| `ArenaControl` | `arena.rs` | `strong_count`, `weak_count`, `live_scoped_children`, `state`, `mode`, `payload`, `drops` |
| `ArenaMode` | `arena.rs` | `DomainRoot`, `Lexical`, `DynamicFree` (parent R0), `DynamicScoped` (lexical parent) |
| `destroy_control` | `arena.rs` | `Alive → Destroying → Dead`. LIFO drops. Assertion `scoped dynamic child outlived its parent`. **Recursive cascade** |
| `Arena::new` | `arena.rs` | immediately allocates a 4 KiB page |
| `RuntimeState` | `arena.rs` | `thread_local` + `RefCell` + `HashMap<ArenaId, ArenaControl>`. Ids are monotonic, no reuse |
| Placement | planner (`memory.rs`), plan 2026-10-06 | construction group: object + owned fields. Arena chosen **before allocation**. No retroactive relocation. `LexicalScope` (scoped) only with a confinement proof. Call arguments and returned `ArenaRef` → `Program` |
| `construct_arena` | `src/mir/build/own.rs` | `ArenaCreateDynamic` and right after it `RegisterStrongRoot { owner, arena: fresh }` |
| `root_object_arena` | `src/codegen/llvm/value_ops.rs` | `bork_arena_root_strong_if_dynamic(owner, object_arena)` when copying a value holding an object (closure env, nullable, enum). **No id-order check** |
| `RefOp::MoveOut` | `src/mir/build/refs.rs` | always `dst: Place::local(..)` |
| Observation | `refs.rs` | `observe` pins Strong/Weak via `retain_strong`. `release_observation` takes `RefObservation` **by value** and does not zero the slot, so an `ObservationRelease` followed by a drop of the registered slot releases the same guard twice (`strong_count` underflow) |
| `bork_ref_equal` | `refs.rs` | first `ref_is_none` (expired Weaks are equal), then `(control, object)` |

---

## 3. Language semantics (normative)

### 3.1 The `Ref<T>` type

- `Ref<T>` is subject to the same restrictions as `ArenaRef<T>`: `T` is a non-nullable `class`, and `Ref<Ref<T>>` and `Ref<ArenaRef<T>>` are not supported.
- Access requires observation (`if val`, `when`, `?.`), just as with `ArenaRef<T>`.
- `Ref<T>` may appear anywhere `ArenaRef<T>` may: local, field, array/`Vec`/`Buf` element, enum payload, closure capture, generic parameter after monomorphization.

### 3.2 Reachability

**Definition (Live).** An object is **reachable** if there is a path from a program root to its arena along counted edges (§5.2). The roots are: the domain (R0), active lexical arenas, values held by active execution frames, and active observations.

- An `ArenaRef<T>` edge from a younger arena to an older one does **not** keep the target alive (Weak).
- A `Ref<T>` edge **always** keeps the target alive, as long as the holder is reachable.
- Reachability is a graph notion. An "independent holder" is a holder reachable from a root by a path that does not lead through the target itself. This is equivalent to ordinary reachability: the shortest path from a root to the target does not pass through the target.

**Unit of life.** An object lives exactly as long as its **logical arena** (§4.1). If an arena contains several objects (a construction group), the reachability of one keeps all of them alive (*arena-granular lifetime*). This is the existing semantics of `ArenaRef<T>`.

### 3.3 Conversions

| Conversion | Semantics |
|---|---|
| `ArenaRef<T> → Ref<T>` | allowed implicitly on assignment to a `Ref` slot. If the source is an expired Weak, the result is `None`. May **extend** the target's life |
| `Ref<T> → ArenaRef<T>` | allowed. The result is classified like a plain `ArenaRef` (may be Weak). May **shorten** the target's life |
| copy, `move`, field store, push to a container | as for `ArenaRef<T>`. Classification relative to the new owner of the slot |

**Property I12.** A non-empty `Ref<T>` never expires: observing a non-empty `Ref` always succeeds. `None` in a `Ref` arises only through assigning `None`, `move`, or conversion from an expired `ArenaRef`.

### 3.4 Examples

```bork
class Node {
    id: i32
    parent: Ref<Node>
    child: ArenaRef<Node>
}

// (a) An independent holder keeps the target alive
fun a(): i32 {
    var keep: ArenaRef<Node> = None
    {
        val p = Node(1, None, None)
        val c = Node(2, p, None)   // c.parent: Ref to the older p (counted)
        p.child = c
        keep = c
    }
    if val c = keep {
        if val p = c.parent { return p.id }   // 1
    }
    return 0
}

// (b) A cycle without a root is reclaimed
fun b() {
    val p = Node(1, None, None)
    val c = Node(2, p, None)
    p.child = c
}
// after exit: p ⇄ c form a cycle without a root → it will be reclaimed (§3.5)

// (c) A plain ArenaRef does not activate adoption
class Plain {
    id: i32
    parent: ArenaRef<Plain>
}

fun c(): i32 {
    var keep: ArenaRef<Plain> = None
    {
        val p = Plain(1, None)
        val q = Plain(2, p)        // q.parent: Weak
        keep = q
    }
    if val q = keep {
        if val p = q.parent { return p.id }
    }
    return 0   // 0 — as today
}

// (d) Conversions
fun d(r: ArenaRef<Node>): ArenaRef<Node> {
    val strong: Ref<Node> = r      // ArenaRef → Ref: counted lease
    val back: ArenaRef<Node> = strong       // Ref → ArenaRef: plain classification
    return back
}
```

### 3.5 Observation contract (relaxed)

**[OWNER DECISION D1]**

1. Every reachable object remains accessible. No policy may destroy a reachable object.
2. An unreachable object **may** remain physically alive until it is collected.
3. A Weak observation (`if val` on an `ArenaRef` in the backward direction) of an unreclaimed object **may** succeed. A successful observation creates a counted lease, so the object becomes reachable again.
4. Once destruction of an arena has begun, observation and upgrade are impossible.
5. From the moment of collection, and therefore on the policy, depend: the result of a Weak upgrade, `IsNone`, `Eq` (expired Weaks are equal to each other), `strongCount` and `weakCount`.
6. As long as no backward lease (§7.2) has arisen in the domain, the collector does not run, and the above operations behave exactly as in Bork before this RFC.
7. `strongCount` and `weakCount` are **runtime diagnostics**, not a stable contract between policies. **[DECISION D6]**

### 3.6 Collection points

- MVP: no public builtin `collect()`. **[DECISION D2]** The runtime test harness exposes `force_collect()`: a full collection (§9.3) performed only in a state satisfying SP (§8.4).
- After `force_collect()` the set of live arenas is **canonical with respect to the current graph and roots** (= the set of reachable ones). This does not mean an identical state for two executions that previously differed in the result of observations (§3.5 item 5).

---
## 4. Logical and physical memory

### 4.1 Logical arena

A logical arena is the unit of ownership and lifetime:

- `ArenaControl` (id, parent, state, counters);
- lease accounting;
- drop registry;
- collection state.

Every object belongs to exactly one logical arena for its whole lifetime. **An object's physical address never changes.**

### 4.2 Payload and physical allocator

```text
Logical arena        ArenaControl · lease accounting · drop registry · collection state
     │
Payload storage      Small { size-class blocks } | Paged (today's Arena) ; large blocks separately
     │
Physical allocator   size classes · spans · allocation bitmaps · page pool
```

- **Small:** the arena holds a list (inline, small capacity) of blocks from the global size classes. An allocation is a new block. `free`/`grow` return the block to its size class. Destroying the arena releases its blocks.
- **Paged:** today's `Arena` (4 KiB pages, bump, free lists). The Small → Paged transition happens once a byte or block-count threshold is exceeded. Existing blocks stay in place.
- **Large:** blocks above the size-class threshold, served by a separate path.
- Lexical arenas remain Paged.

The sizes of `ArenaControl`, `SmallPayload`, `BlockRef` and `DropEntry` are **design targets** (hot control ~64 B), verified by `size_of` in tests, taking padding and span metadata into account. **[AUDIT A6]**

### 4.3 Consequence: floating garbage

The arena is the smallest unit of reclamation. A `Ref` to a small object in a large construction group keeps the whole group alive. Size classes solve the problem of small arenas occupying a full page, but **not** the retention of large groups. Mitigations, in order: (1) construction group boundaries in the planner, (2) only then possibly relocation in a separate RFC.

---

## 5. Formal model

### 5.1 Nodes and lease owners

```text
R0                 domain (root, lives for the whole process)
L                  lexical arenas (Alive ⇒ root; no counter)
D = D_free ∪ D_sc  dynamic arenas (counter rc); D_sc = DynamicScoped
```

Every **counted lease** has a logical owner:

```text
LeaseOwner =
    ExternalRoot                 // R0, the domain's global roots
  | LexicalOwner(l)              // lease registered in lexical arena l (e.g. a hidden root)
  | ScopedTemporary(scope)       // temporary value of a frame/region; lives no longer than scope
  | ScopedObservation(scope)     // observation guard; lives no longer than scope
  | DynamicOwner(d)              // lease stored in the payload or drop registry of arena d ∈ D
```

The physical storage location (register, LLVM local, slot) does **not** determine the owner. The owner is determined by the protocol (§5.5).

**Three owners, not one (#468).** A counted lease has three separate answers, and the verifier (§17.1) keeps them apart:

- the **classification owner**: the arena(s) whose kind the handle carries (`carrier`: `Arena`/`Borrow`/`Weak`/`Strong`/`Back` is decided against it, §5.2). A copy keeps the classification of its source;
- the **lease owner**: the arena whose `LeaseOwner` the counted lease is attributed to (the destination of `Create`, `Rehome`, `Store`, the arena current at a clone). Conf, L0 and I1 are judged against it;
- the **cleanup owner**: the arena or protocol that performs the single `Release` (the `RegisterDrop` arena of a slot, the drop glue of an enum, array or object field, the callee that consumed a moved argument, the registry of an observation).

They may coincide but need not, and none is derived from another. A fact that names none of them is *unknown*, never "the current arena", never "no obligation" and never "may be taken over": an unknown owner can neither supply a proof nor remove a duty. A lease that exists on no path (`None`) is a different thing again: it has no owner because it has no lease.

**L0.** `owner ≠ target` for every lease with a `DynamicOwner`. A self-reference inside an arena is an uncounted `RefKind::Arena`. The runtime MUST assert L0 at every attribution point (§5.5), including in `register_strong_root`.

### 5.2 Edges and `RefKind`

Handle classification (`adaptive` follows from the static type of the target slot):

```text
classify(owner_arena, target, adaptive):
    owner_arena == target                    → Arena    (not counted)
    target is a strict ancestor of owner_arena → Borrow (not counted)
    if id(owner_arena) < id(target)          → Strong   (counted, Ordered; unchanged relative to today's classify_internal)
    if adaptive                              → Back     (counted, Backward; the only change: the branch id(owner) > id(target))
                                             → Weak     (not counted; metadata weak_count)
```

| `RefKind` | Counted | Lease class | Notes |
|---|---|---|---|
| `None` | — | — | empty |
| `Arena` | no | — | lifetime follows from the lifetime of the same arena |
| `Borrow` | no | — | the target is an ancestor (R0 or lexical) |
| `Strong` | yes | Ordered | `id(owner) < id(target)` |
| `Weak` | no | — | `ArenaRef` only. Observation may fail |
| `Back` | yes | Backward | `Ref` only. `id(owner) > id(target)` |

Other counted leases that are not handles:

| Source | Owner | Class |
|---|---|---|
| `RegisterStrongRoot` after `ArenaCreateDynamic` | Lexical / Dynamic / ScopedTemporary (result sink) | Ordered or External. The target is fresh, so it has the maximum id |
| `root_strong_if_dynamic` (copies of a value containing an object) | owner of the copy | Ordered **or Backward** (hidden backward lease, §7.3) |
| observation pin | ScopedObservation | External |
| temporary (in-flight) handle | ScopedTemporary | External |

The graph's edges are `owner → target` pairs for leases with a `DynamicOwner`. Leases of the other classes are **external** to D. `rc(n)` is the number of all counted leases with `target = n` (I3).

### 5.3 Structural invariants

| # | Invariant |
|---|---|
| **L0** | no self-lease (§5.1) |
| **I1** | a `Strong`/`RegisterStrongRoot` lease with `DynamicOwner(o)` has `id(o) < id(target)` |
| **I2′** | every cycle of counted edges lies in D and contains a Backward lease. *Proof:* non-D sources have no incoming edges (`retain_strong` requires a dynamic target). In a cycle ⊆ D the sum of id increments is 0, so a decreasing edge exists. L0 rules out a one-element cycle |
| **I3** | `rc(n)` = number of counted leases with target `n` |
| **I5′** | the target of every non-empty `Ref` and of every Backward lease belongs to `D_free` |
| **Conf** | §5.4 |
| **I6** | an arena in state `Draining`, `AwaitingChildren` or `Dead` accepts neither `retain_strong` nor upgrade |
| **I12** | a non-empty `Ref` does not have `RefKind::Weak` |

### 5.4 Conf — closure of DynamicScoped arenas

```text
Lifetime(x)  = lifetime interval of owner x
Scope(L)     = owners whose Lifetime ⊆ Lifetime(L):
               LexicalOwner(L) and lexical descendants of L,
               DynamicOwner(b) for b ∈ D_sc with parent(b) ∈ Scope(L),
               ScopedTemporary(s) and ScopedObservation(s) for s nested in L

Conf:  ∀ counted lease (owner → B), B ∈ D_sc, parent(B) = L :  owner ∈ Scope(L)
```

For temporary leases and observations it is not enough that they were created during the lifetime of L. They MUST be released before L is finalized (`LeaseLifetime ⊆ Lifetime(L)`). A `DynamicOwner(f)` with `f ∈ D_free` never belongs to `Scope(L)`.

**Lemma S1.** Given Conf, I2′ and I5′, no cycle of counted edges contains an arena from `D_sc`.
*Proof.* An edge entering `B ∈ D_sc` in a cycle has a dynamic owner in `Scope(parent(B))`, i.e. one belonging to `D_sc`. By induction along the cycle, all of its nodes belong to `D_sc`. By I2′ the cycle contains a Backward lease whose target belongs to `D_sc`, which contradicts I5′. ∎

**Lemma S2.** Given Conf and S1, `pop(L)` destroys all `D_sc` arenas with parent L solely through RC and the worklist (§10.1), without a collector.
*Proof.* At the moment L is finalized, all leases to these arenas have owners whose Lifetime has already ended (LexicalOwner L after the drops of L, descendants, temporaries, observations), or owners from `D_sc` under L. The `D_sc` subgraph under L is acyclic (S1) and has no edges from outside, so RC reduces it to zero. ∎

**Enforcement.**

1. **Planner (primary guarantee).** The confinement proof for `LifetimeDomain::LexicalScope` MUST cover all potential lease owners: fields and containers of any arenas, hidden ownership leases (`root_object_arena`), observation guards, temporary handles passed out of the scope, and `AdaptivePublication` (§6.1). Rule **P3**: if a flow (provenance) can create a lease from an owner outside `Scope(L)` to a group planned as `LexicalScope(L)`, the group moves to `Program` (`D_free`). Propagation continues to a fixed point. P3 **may** change the placement of programs that work today (e.g. a temporary Free → Scoped lease released before `pop`). The change must be measured. **[AUDIT A2]**
2. **Runtime (defense in depth).** On attributing a lease to `B ∈ D_sc`:
   ```rust
   assert!(owner_is_confined_to(owner, parent(B)), "counted lease escapes scoped arena (planner bug)");
   ```
   For `LexicalOwner`/`DynamicOwner` the check is `is_ancestor_or_self(parent(B), owner_arena)` (O(depth)). For `ScopedTemporary`/`ScopedObservation` the runtime does not know `scope`, so the condition is a **static obligation of the planner and the MIR verifier**, and under `debug-runtime` the ledger checks it (§11.1): a lease released after the finalization of L is an error.
3. **Audit:** a `scoped_escape_attempts` counter in `BORK_LEASE_AUDIT` (§11.2).

An assertion violation is a **compiler bug**. A correct user program MUST NOT lead to a panic: the planner chooses `D_free` or rejects the program statically.

### 5.5 Lease protocol and T1

The logical model (oracle, §11.3) operates on:

```text
Acquire(owner, target)      // rc += 1
Release(owner, target)      // rc -= 1
Clone(owner, target)        // = Acquire for the same owner
Transfer(old, new, target)  // owner change, rc unchanged
```

**Attribution points** (the runtime knows the owner and the target): `bork_ref_create*` (source), `bork_ref_store*`/`rehome*` (destination owner), `register_strong_root(owner)`, `root_strong_if_dynamic(owner)`, `register_observation_drop(owner)`.

**T1 (transfer contract).** Changing the owner of a counted lease is allowed only as:

- (a) `MoveOut`/`SlotTake`: `DynamicOwner`/`LexicalOwner` → `ScopedTemporary`. The protected temporary root does not reduce the reachability of the target or its dependencies;
- (b) `Store`/`Rehome`/`StoreTake`: implemented as `Acquire(new) ; Release(old)` (retain-before-release, as today in `refs.rs::store`).

**Protected copy.** `Clone` (the same-owner copy) is not a transfer. It keeps the classification of its source, creates one lease attributed to the arena current at the clone, and needs no `Rehome`. At runtime the copy retains a strong count for `Strong` and `Back`, only a weak count for `Weak`, and nothing for `None`, `Arena` and `Borrow`; the verifier does not know the class, so it checks the clone **as if it were counted** (Conf, confinement, one release), which is the conservative side: a copy whose source classification is known or unknown, whose target may be an earlier instance of an arena, or whose owner cannot be named is accepted as long as the existing evidence (Conf, `carrier`, `outlives_holder`, SP) holds; the absence of one owner identity is not a reason to reject it. A function result is classified where it is materialised: `Rehome` to the result sink classifies the handle against the sink, so a direct copy may be `Strong` and the same value returned by a function `Weak` in the same region. This follows from classification against the real arenas and is not a rule "a function result is `Weak`".

**Takeover.** Moving a lease to a different owner happens only through the operations above: `Store`, `Rehome`, `StoreTake` and the `ScopedTemporary` step of `MoveOut`/`SlotTake`. A bitwise move of a handle, or a registration alone, does not change an owner. One takeover keeps the class instead of deciding it again: the value of a block on its way to a region of the same function (below). Each such operation is checked where it happens (Conf against its destination owner; an owner or target read from an earlier instance of an arena gets no order exemption), and acquire comes before release.

**The value of a block (#591).** An `ArenaRef` that is the value of an `if`, a `when` or an `if val`, and goes on to a region of the same function around it, is a `Rehome` with `keep`. Without the block it would be a copy, and the block does not change the class either:

| kind before | after | lease |
|---|---|---|
| `Strong` | `Strong`, the same handle | the one it has; the region around the block takes it over. No acquire, no release, no edge changes |
| `None` | `None` | none |
| `Arena`, `Borrow`, `Weak` | as `Rehome` classifies it for the new owner | as for any `Rehome` |
| `Back` | not an `ArenaRef`; a `Ref` gets an ordinary `Rehome`, which counts wherever it goes | as for any `Rehome` |

A `Strong` handle classified again for a region younger than its target would be `Weak`, and the object would go with its last lease. The others hold no lease that could be lost, and one that is good only as long as the arena it was read from must be made anew. The verifier asks for a moved temporary, one `ArenaRef` type on both sides, and a region around the statement that has an arena of its own; Conf judges it as counted, like a clone. `keep` says how a value is transferred: it proves nothing about where an object is, and nothing about which arenas are traced. The result of a function, a place in an object, a conversion and `?.` are classified for their own owner as before.

**A converting store without its rehome (#526).** `x.f = r`, with `r: ArenaRef<T>` and the field a `Ref<T>`, is `Clone ; Rehome(O) ; Store(O)` in MIR, and the verifier judges it so. The store
makes the handle for `O` itself, so codegen leaves the rehome out and gives the clone to the store (`mir/rehome.rs`). It does so only if all of this is shown: the three statements are adjacent, the
two temporaries are used for nothing else, both owners are the same arena, the slot is an adaptive place in an object and the value an `ArenaRef`, and `r` is a local whose every value was made for a lexical arena. Everything
else keeps its rehome. In particular a **field** as the source does: it may hold a handle without a lease (`Arena`), and then the drop of the rehomed handle is the only event of the assignment. And so does the
**plain** class: there the slot may get a `Weak` handle and the last lease goes at another point. The lease in the slot, what is alive, D, the candidates and the generation are the same as with the rehome
(proof and counterexamples: `docs/mir/data/526/m0/`). If the slot takes a counted lease, one lease in flight
is gone, and once the backward gate is open also its E1 event and, with a dynamic `O`, one step of the graph epoch (§12.1). For `None`, or `O` itself as the target, the rehomed handle held no lease.

**Cleanup obligation.** Every counted lease is released exactly once. A lease that lands in a variable owes a `RegisterDrop` of that variable in exactly the arena that owns it, and the obligation follows the value, not the shape of the MIR: a `Clone` into the variable, a `Move` of a live `Ref` temporary into it however many temporaries and `Move`s lie between, and a `Call`/`CallClosure` result written into it all create it. It is discharged by that registration, or handed over by an operation the contract provides for. These hand-overs apply to a value that has **not landed in a variable**: a `Store` of the temporary into a slot (the slot's protocol releases), the temporary passed to a call as an argument (the callee owns it), an existing registered slot, drop glue of an object, enum or array. Handing the temporary over avoids creating a variable obligation; passing a variable that already owes one to a call does not clear it. At a join of CFG paths the obligations are the union: one path that still owes a release keeps it for the whole join. An overwrite, a return, a call result written over it or the end of the region with the obligation open is T1, and a second registration is a double release. An unknown owner or a `None` result does not discharge it.

**Who gives the lease (#541).** An operation that takes a lease over gets it from a `Ref` temporary: a call for a `Ref` parameter, `Store`, `Rehome`, `SlotStore`, `Drop`, `Count`, `Eq`, an assignment to a variable, and a closure for a capture its environment owns.
Whatever made the temporary (`Clone`, `MoveOut`, `Create`, `Rehome`, a call, a slot read) gave it one lease, and the temporary is live and handed on once. A variable, a parameter and a field keep their lease and release it themselves, so a `Copy` or a `Move` of
such a place hands on a lease nobody acquired: `call same(copy _1)` is T1, `_3 = ref_clone copy _1; call same(move _3)` is right. `Observe`, `IsNone`, the source of a `Clone` and a capture the environment does not own only look, and a constant has no lease. The verifier (`check_takes`)
checks the operand and nothing more: not which operation made the temporary, and nothing about references inside an enum, an array or a closure that is copied or moved as a whole.

A bitwise write of a `RefHandle` into a slot of a different owner is forbidden. Exception: a copy within a single arena whose source is zeroed before the nearest safepoint (e.g. `Buf` grow).

**Event lemma.** Every operation that can cause a loss of reachability generates a `Release` on the target of the removed edge:

- `Store` (b) and drop are an explicit `Release`;
- (a) does not reduce reachability;
- destroying an arena performs a `Release` for each of its leases (drop glue).

A future optimization that introduces a transfer without `Acquire;Release` MUST generate an equivalent candidate notification. **[AUDIT A1]** State of `main`: `MoveOut` targets only a local (`src/mir/build/refs.rs`).

**Raw buffer growth between arenas (#467).** The `Buf` grow exception above is a copy *within one arena*; it is not a protocol that moves storage between arenas. `BufGrow` and `SegGrow` allocate in the arena of `this`, and a `SlotStore` of a text or a `Ref` allocates or stores there too, so each needs the buffer to be owned by exactly that arena. Ownership and the agreement of the two arenas MUST be proven by the verifier before LLVM is emitted; neither the backend nor the runtime resolves a mismatch, and nothing here transfers storage automatically. A proof is one shared rule (`prove_owner`) over *all* storages a name may have (not the joined owner): an empty buffer has no storage and is accepted by a grow but not by a store into an arena; several storages are accepted only when every one is a new allocation of this body and the owner is proven; a field's storage, a parameter's together with another storage, or storage nobody recorded is not. `Own::Fresh`, `Own::RefArg` and `Own::AnyScoped` are never an owner proof (two of them may be two arenas), and an owner nobody can name is unknown, not equal.

A callee may *forward* the existing storage of an argument (`Forwarded(i)`): the result is that storage, never a new allocation and never fresher than the argument was. A requirement a body can only meet through a parameter's arena (`(buffer argument, arena argument)` with `AllowEmpty` or `Strict`) is part of the body's contract and is proven by its callers at the call; a body that cannot export a contract (recursion, a duplicated name, no normal return, a closure body, no summaries) keeps the requirement as a T1 error in its own body. An unproven contract is a T1 error, never a deferral.

### 5.6 Observation lifecycle (O1)

```text
Unregistered → Released
Unregistered → Registered → Released
```

Release (explicit `ObservationRelease` or the drop registry) MUST **consume** the slot:

```rust
fn release_observation_slot(o: &mut RefObservation) {
    let old = std::mem::replace(o, RefObservation::none());
    if !old.guard.is_null() { release_strong_internal(old.guard); }
}
```

Repeated cleanup of a slot in the `Released` state does not perform a release. This is a fix to existing code: `release_observation` (`refs.rs`) and `bork_ref_release_observation_ptr` do not zero the slot, and `drop_observation_runtime` reads it without zeroing. An explicit `ObservationRelease` (`src/mir/build/own.rs`) and a drop registered by `ObservationRegister` (`src/codegen/llvm/lower.rs`) can therefore release the same guard twice. The fix is independent of `Ref`. **[AUDIT A3]**: does a MIR path exist with registration, explicit release and drop of the same slot.

---

## 6. Compiler

### 6.1 Planner

- **P1′.** `AdaptivePublication` is a kind of escape propagated by provenance analysis, not only by the slot type. Every flow of a value (direct, through a conversion, generic, enum, container or closure) into an `adaptive` operation invalidates the confinement proof of the target, so the target goes to `Program` (`D_free`).
- **P3.** §5.4.
- The current state simplifies P1′: call arguments and returned `ArenaRef`s are already `Program`. Future interprocedural escape summaries MUST carry `AdaptivePublication`.

### 6.2 MIR

| Change | Description |
|---|---|
| `RefOp::{Create, Store, Rehome}` + `adaptive: bool` | from the type of the target slot. The verifier rejects a classifying `RefOp` without an explicit flag |
| `StmtKind::CollectionSafepoint` | §8.4. Lowering: `if pending_flag { bork_gc_poll_tracked() }` |
| verifier | SP (§8.4), T1 (§5.5), O1 (§5.6) |

Reclassification sites in codegen (state of `main`) get `adaptive` from the type: `lower.rs` (`RefOp`), `value_ops.rs` (closure copy, enum copy, element copies), `buf.rs`, `ref_ops.rs`, `mir/build/{own,place,refs,stmt}.rs`. **[AUDIT A1]**

### 6.3 Runtime ABI

| Entry point | Change |
|---|---|
| `bork_ref_create_adaptive(_out)`, `bork_ref_store_take_adaptive(_ptr)`, `bork_ref_rehome_adaptive(_out)` | new. They call `validate_adaptive_target` and `classify(.., adaptive = true)` |
| `bork_ref_{clone_same_owner, move, drop, observe, equal, is_none}` | unchanged. `Back` is treated like `Strong` |
| `bork_ref_release_observation_ptr`, observation drop | consuming (O1) |
| `bork_gc_poll()` | safepoint (§8.4) of code that promises nothing about the graph hooks: never uses a certificate (§9.6) |
| `bork_gc_poll_tracked()` | safepoint of code that emits every hook of §9.5; may use a certificate (§9.6). Optional: the compiler emits a weak definition that calls `bork_gc_poll()`, so an archive without the symbol still links |
| `bork_force_collect()` | test harness only |
| `RefKind::Back` | new `repr(u8)` variant |

`validate_adaptive_target(target)` MUST be executed in **every** `adaptive` operation, regardless of the resulting `RefKind` (I5′). The `RefHandle` layout does not change.

---
## 7. Graph of counted dependencies and the gate

### 7.1 Trace and the TE / TE+ conditions

The arena's drop registry is extended with a **glue kind** (`RefSlot`, `BufRefs`, `VecRefs`, `StrongRoot`, `Observation`, `Enum(id)`, `Closure(id)`). From it the runtime derives both `drop` and `trace`. `trace(d)` enumerates the leases from `DynamicOwner(d)`: `Strong`/`Back` handles and `StrongRoot` entries. It does not enumerate `Weak`, `Arena`, `Borrow` or observations.

For a set `S ⊆ D`: `Enum(S)` is the multiset of edges returned by `trace` for owners in S, and `Leases(S)` is the multiset of actual counted leases whose owner is in S.

- **TE (safety):** `Enum(S) ⊆ Leases(S)`. Over-approximation breaks memory safety.
- **TE+ (precision):** `Enum(S) = Leases(S)`, each lease exactly once. Under-approximation yields only conservative retention.

Rules supporting TE+:

- a `RefHandle` slot belongs to exactly one registry entry;
- `move` zeroes the source;
- old buffers are zeroed after a grow;
- a block with registered slots is not returned to the free list while an entry exists;
- bitwise copies outside T1 are forbidden.

**[AUDIT A4]**: verification with the ledger (§11.1) on the whole corpus.

### 7.2 The backward-edge gate

```text
domain.backward_seen: bool   // monotonic false → true, never goes back
on attributing a lease (DynamicOwner(o) → t) with id(o) > id(t):
    assert t ∈ D_free           // I5′
    backward_seen = true
```

**Theorem G.** As long as `backward_seen == false`, the graph of counted edges is acyclic (I2′), so arena-level RC is complete and the collector is not needed.

**Theorem G2.** A dead cycle can arise only after the gate is flipped, so buffering candidates from the moment of the flip does not lose events.

Guarantee for programs without backward leases: they **do not require running the collector**. No performance regression and identical behavior of the existing corpus (the cost of the conditions, the new allocator, the changed destruction order) must be confirmed by tests and benchmarks (§13).

### 7.3 Hidden backward leases

`root_strong_if_dynamic` can create a Backward lease without a `Ref`.

- **Normative goal:** ordinary code without `Ref` does not require cycle collection.
- **Implementation condition:** all counted dependencies without `Ref` retain proven acyclicity.

Procedure: first an audit (§11.2, `hidden_backward_leases` counters), then the decision **[OWNER DECISION D3]** among:

- a placement fix;
- a fix to ownership boundaries;
- a change to the hidden-ownership mechanism;
- static rejection of the flow;
- a deliberate extension of the collector's scope.

Replacing a hidden lease with Weak is **not** permitted without a proof that it does not lead to a UAF of a direct object handle.

---

## 8. Reachability, safety and safepoints

### 8.1 Definitions

```text
internal_S(n)    = |{ e ∈ Enum(S) : e.target = n }|
external_S(n)    = rc(n) − internal_S(n)
BoundaryRoots(S) = { n ∈ S | external_S(n) > 0 }
Reachable(S)     = closure(BoundaryRoots(S), Enum(S))
Garbage(S)       = S − Reachable(S)
```

BoundaryRoots need not be true roots. They can be kept alive by dead arenas outside S, which is safe but conservative.

### 8.2 Safety

**Safety Lemma.** TE ⇒ `Garbage(S) ∩ Live = ∅`.
*Proof.* Let `n ∈ S` be reachable and let P be a path from a true root to n. Choose on P the **last** edge `e = (u → v)` not belonging to `Enum(S)`. Such an edge exists, because the first edge of P leaves a root, that is, from outside D. The lease e was not subtracted, so `external_S(v) > 0`, hence `v ∈ BoundaryRoots(S)`. The remainder of P from v to n consists of edges from `Enum(S)` with nodes in S, so `n ∈ Reachable(S)`. ∎

### 8.3 Precision

**Precision Lemma.** TE+ and `S = D` ⇒ `Garbage(D) = D − Live`.
*Proof.* Under TE+, `external_D(n)` > 0 exactly when n has a lease from outside D (root, lexical, temporary, observation). The closure over all edges of D is therefore exactly the reachable set. ∎

### 8.4 SP — the safepoint condition

Collection (any policy, including `force_collect`) is allowed **only** at a `CollectionSafepoint` that satisfies:

> **SP.** Protection depends on the kind of value:
>
> - **Direct access to a payload** (a successful observation, borrow and mutable borrow, direct handles to class objects, observation guards, pointers to fields and container buffers, values returned between regions, values being materialized), if it can be used after the safepoint, has a proven arena **protection path**: an external counted lease, an observation pin, a counted edge from another protected object, a hidden ownership root, or another existing lifetime invariant.
> - **Strong and Back** protect themselves: they have their own counted lease.
> - **Arena and Borrow** are protected structurally (the same arena or an ancestor).
> - **Weak** does not require protection of its target. Safe inspection of metadata is enough (`weak_count`, the control block is alive, §10.2). The `object` field may be stale after a collection, so it may be used only after a successful observation, and it is the observation and the payload access that require protection, not the handle itself.
>
> Requiring target protection for every Weak would be a mistake: a local Weak after a loop backedge may point to a cycle without a root, so SP would be unsatisfiable, and pinning the target would block collection of that cycle.
>
> Additionally: there is no open T1 window (a bitwise copy before zeroing), no observation is in the transient state O1, no object is under construction, no `drain` or `destroy_set` is in progress in the runtime (`in_destruction == false`), and there is no active `borrow_mut` of `RuntimeState`.

SP does not require pinning every pointer or stack maps. The compiler uses the existing ownership and borrow evidence.

Collection is **not** run inside `bork_arena_pop` or `bork_arena_reset`, because arena lifetime boundaries are not automatically safepoints.

**Emission (MVP):**

- at the instruction boundary immediately after `RegionExit`/`RegionReset` of block regions;
- on **every** loop backedge (a loop without allocation has no region);
- before `return`;
- on entry to functions that contain calls (recursion).

The MIR verifier is the source of truth for SP. **[AUDIT A5]**

**Entry points (#500).** Generated code calls `bork_gc_poll_tracked`. Calling it is a promise that this compiler reports
every graph mutation (§9.5, H1-H7). The compiler also emits a *weak* definition whose body only calls `bork_gc_poll`: a
runtime archive that has the strong symbol overrides it, an older archive falls back to the ordinary poll. A program
of an older compiler calls `bork_gc_poll` and keeps the ordinary collection on the release runtime. Under `debug-runtime`
that holds only for compilers from 6374bfb on: an earlier one lacks the `SlotTake` hook, and the re-trace checkpoint (§9.5)
may rightly abort its programs. Both polls MUST sit in one archive member: a weak definition never extracts one by itself. If a later runtime needs a hook this symbol
does not promise, it MUST introduce a new symbol and stop treating this one as tracked.

Hoisting a poll out of a loop is allowed only if there is no pending work before entering the loop, the pending work has been fully handled, or a periodic poll is kept inside the loop.

---

## 9. Collection policies

### 9.1 Common contract

```rust
enum Policy { RPure(Trial), RHybrid(Trial, Budget), T(MarkSweep) }   // static dispatch

trait CyclePolicy {
    fn on_gate_open(&mut self);
    fn on_create(&mut self, a: ArenaId);              // T: add to the set D
    fn on_decrement_nonzero(&mut self, a: ArenaId);   // R: buffer; T: work counter
    fn on_destroy(&mut self, a: ArenaId);
    fn has_pending(&self) -> bool;
    fn collect(&mut self, rt: &mut Runtime, mode: Mode);  // Mode: Incremental | Full
}
```

- The policy is chosen once, at domain initialization: `BORK_ADAPTIVE_GC=rc|rc-hybrid|tracing`. The compiled code is identical.
- Shared metadata: `rc`, `weak`, `state`, flags, the drop/trace registry.
- Policy-specific metadata: R has a `buffered` bit and a buffer, T has membership in D. Both use a side table (`trial`, colors/marks) allocated for the duration of a collection.
- `force_collect()` = `collect(Full)`, that is, a full count-rooted mark-sweep (§9.3) in both policies.

### 9.2 Policy R — candidate-based trial deletion

```text
on_decrement_nonzero(a):           // only a ∈ D, only after the gate
    if !buffered(a): buffered(a) = true; next.push(token(a))
    if next.len() > CAP: request_full_collection()     // overflow: we do NOT drop entries
    request_collection()

collect(Incremental):
    batch = take(&mut next)                            // new events → new generation
    for tok in batch: if alive(tok): buffered(a(tok)) = false   // full token (index+generation)
    S = ForwardClosure(alive(batch))                   // iteratively, over Enum
    destroy_set(Garbage(S))                            // §10.2
```

**Coverage invariant (CI).** At a stable safepoint, after the RC cascades have finished:

```text
ResidualGarbage ⊆ ForwardClosure(Pending)
```

where `ResidualGarbage` is the dead arenas of D that survived RC, and `Pending` is the buffer entries (of all generations).

*Maintaining CI* (a sketch to be formalized in the oracle):

1. Before the gate the graph is acyclic, so `ResidualGarbage = ∅`.
2. Adding an edge does not reduce reachability.
3. Removing an edge `(u → t)` can reduce reachability only in the subgraph reachable from t.
4. If `rc(t)` stays > 0, t goes into the buffer (Events Lemma), so the newly dead nodes are in `ForwardClosure(t)`.
5. If t dies, its drops perform `Release` for its edges and we apply steps 3–5 recursively (worklist).
6. `MoveOut` into a protected temporary does not reduce reachability.
7. Candidates generated during a collection go into the next generation.
8. Entries removed from the buffer concern only destroyed arenas (checked with the full token). A live candidate is not removed without analysis, with two proven exceptions: a valid liveness certificate (§9.6) shows `ResidualGarbage = ∅`, so CI holds with an empty buffer; and a candidate proven live, by an external root of its own or by a path from another candidate, may leave the buffer (Lemma P and Lemma B, §9.7).
9. Resurrection through Weak upgrade (§3.5) reduces `ResidualGarbage`.

**Theorem R (completeness of a single collection).** CI, TE+ and batch = whole buffer ⇒ `Garbage(S) = ResidualGarbage`.
*Proof.* Take a dead node `n ∈ S`. Every counted lease to n comes from a dead owner, because a live owner would make n reachable, and temporaries and observations are live roots. A dead owner not destroyed by RC belongs to `ResidualGarbage ⊆ S` (CI). Under TE+ `internal_S(n) = rc(n)`, so dead nodes are not BoundaryRoots and are not reachable from live ones. Hence `Garbage(S) ⊇ ResidualGarbage`. The Safety Lemma gives the reverse inclusion. ∎

With a partial batch (a size limit), completeness requires multiple collections. Each reduces `ResidualGarbage`, and `collect(Full)` reaches the fixed point.

**Complexity:** O(|S| + |Enum(S)|) per collection. In the pessimistic case of repeated decrements on a large live graph, the cost is O(k·N), where N is the size of that graph. There is no amortized-cost guarantee.

### 9.3 Policy T — count-rooted mark-sweep

```text
collect(Full | Incremental):
    S = snapshot(D)                                  // frozen; membership changes → next collection
    trial[n] = rc(n) for n ∈ S
    for n ∈ S: for (n → t) ∈ trace(n), t ∈ S: trial[t] -= 1
    roots = { n ∈ S | trial[n] > 0 }
    mark from roots along trace within S (iteratively)
    destroy_set(S − marked)
```

- Complete in a single pass (Precision Lemma).
- Complexity O(|D| + |E_D|) per collection.
- The mutator does not pay for a buffer, it only increments a work counter.
- Delays reclamation until the trigger.

### 9.4 Policy R-hybrid

R with a budget: when R's work since the last `Full` collection exceeds `β·(|D| + |E_D|)`, the next collection is `Full`. This is a **heuristic**. It limits the number of local analyses between full collections, but does not by itself guarantee a constant amortized cost. In comparative benchmarks pure R (`RPure`) MUST be available separately. **[OWNER DECISION D5]**

**Implementation note (#392, M7: R-pure and R-hybrid).** Policy R-pure (`BORK_ADAPTIVE_GC=rc`) and R-hybrid (`BORK_ADAPTIVE_GC=rc-hybrid`) share `TracingT` via an optional `Trial` state, with a second `Membership` (`next`) acting as the deduplicated candidate buffer (`pos` serves as the `buffered` bit).

- *Tokens and soft cap.* Candidate tokens are `ArenaId` values (monotonic in M7; slot generations are #393). Dead tokens remain in `next` until the batch is analysed: `collect` filters them against `D` for `Incremental`; a `Full` batch discards the seeds. Dead tokens count conservatively toward `CANDIDATE_CAP = 1024`. `CANDIDATE_CAP` is a **soft threshold** that sets `full_requested` when `next.len() > CANDIDATE_CAP`; it is **not** a hard buffer-memory limit and never drops candidates.
- *Events and gate.* E1 buffers `id` when `id ∈ D`. E2 buffers `owner` when `owner ∈ D`. E3 (the gate flip) backfills `D` for all policies, but seeds work only in Policy T; R relies on Theorem G2 (§7.2) and starts with an empty buffer.
- *Three separated contract properties.* (1) **CI always:** at every stable point `ResidualGarbage ⊆ ForwardClosure(alive(next))`, regardless of `full_requested`. (2) **Mode selection:** `take_work` chooses `Full` iff `force_full || full_requested || (hybrid && spent > budget)`, otherwise `Incremental`; because a sound `Incremental` produces the same survivors as `Full` (Theorem R), mode selection is verified using deliberately hidden cycles (`E2_DISABLED`) and `budget()`. (3) **Generation separation and completeness:** `take_work` runs only after all blocking preconditions pass (a blocked poll leaves `next`, `full_requested`, `spent`, `budget` and pending publication untouched) and atomically detaches the current generation into a local `Batch`. Events emitted during destruction — including a new overflow setting `full_requested` — accumulate into the fresh `next` and are never cleared when the finished collection returns. `force_collect()` that executes runs `Full` and consumes the old generation's `full_requested`; a blocked or pre-gate call consumes nothing.
- *Incremental analysis and `D` completeness.* `Incremental` reuses `analyze` with `s = Cow::Owned(seed)` and `d = Some(members)`, growing `S = ForwardClosure(alive(batch))` iteratively while preserving edge multiplicity. Stats report `members = |S|` and `edges = |E_S|`. Release builds do not scan `D` during `Incremental`; under `debug-runtime`, full completeness and membership of `D` (including `StaleMember`, `IncompleteSnapshot` and uniqueness) are verified for both `Full` and `Incremental` outside the `O(|S| + |E_S|)` bound.
- *Membership is read from the control (#518).* Once the gate is open, `v ∈ D ⟺ control(v)` is Alive and dynamic; whether it is open only `D` itself says. The gate
  fills `D` from the controls, a new arena joins with its control, the mode never changes, and nothing asks between the two steps that end an arena (Destroying, out of `D`).
  So events and analyses use the control they have already looked up; `D` keeps its list and index for `Full` and for removal. `debug-runtime` compares both at every event
  and end of an arena, and all of `D` at every analysis. A release build no longer notices a `D` that disagrees, except in a `Full` (`StaleMember`).
- *Hash of `ArenaId` (#518).* The maps keyed by an arena (the controls, `D`, the candidates, `S`, the changed counts of a certificate, the duplicate check of
  `destroy_set`) hash the id with the splitmix64 finalizer, not with SipHash. That is enough because the runtime gives out the ids itself, counting up and never
  twice; it is not a cryptographic hash and does not withstand chosen keys, so these maps are for the runtime's own `ArenaId`s and nothing a program can choose.
  **Maps that are made independently have different seeds:** each takes the next one of a sequence that belongs to the thread, starts at random and goes on in fixed
  steps. The seeds are distinct, not independent random draws. Moving a map, `mem::take` included, carries its seed along, and a clone has the seed of its original;
  otherwise a seed never changes. The reason: reading a map gives the ids in the order of their hashes, and writing them in that order into a growing map with the
  same seed costs superlinear time. The gate copies the controls into `D`, two maps made independently. (It makes room first, but does not have to rely on that.) No
  map is filled from its own clone. The order of a map, and with it that of `D`
  and of the drops inside one garbage set, is as unspecified as before.
- *R-hybrid sampled budget.* R-hybrid charges `stats.members + stats.edges` once per executed collection (after `analyze` succeeds and before `destroy_set`), using checked arithmetic that fails closed via `collector_abort` on overflow. An executed `Full` sets `budget = HYBRID_BETA * (|D| + |E_D|)` (`HYBRID_BETA = 1`) and resets `spent = 0`; an executed `Incremental` adds `|S| + |E_S|` to `spent`. The denominator is explicitly **sampled** at the last executed `Full` (from pre-`destroy_set` `|D| + |E_D|`, not recomputed by scanning `D` on every `Incremental`). Starting from `spent = 0, budget = 0` with strict `spent > budget`, the first non-empty run is `Incremental` unless forced or `full_requested` is set (charging its cost), and the next unblocked poll with a candidate (or `EAGER` safepoint) runs `Full`. Blocked polls and read-only `analyze_now()` calls never alter `spent` or `budget`. Both `CANDIDATE_CAP` and `HYBRID_BETA` are implementation constants to be tuned in #394.
- *Cost distinction.* The graph-analysis step is `O(|S| + |E_S|)`; total collection cost additionally includes real registry/trace-glue enumeration for `S` and, under `debug-runtime`, ledger and full-`D` checks. The `members + edges` budget is a heuristic, not an exact wall-clock measurement or a constant amortized-cost guarantee.

- *Certificate (#500).* `full_requested` (soft cap) and `spent > budget` are cost heuristics, neither encodes a required
  recovery: under CI an `Incremental` would find the same garbage. A certified no-op (§9.6) may therefore replace either
  `Full`. It clears `full_requested` with the generation it belongs to and leaves `spent` and `budget` as they were, so
  with `spent > budget` the first real analysis afterwards is still `Full`.
- *Pruning (#501).* A `Full` that is due (soft cap or budget) runs before any pruning, so §9.7 never cancels one. Pruned
  generations charge nothing, as no analysis ran; later `Full`s may therefore fall at other polls than without pruning. By
  Theorem R that changes neither the garbage found nor when.
- *Truncation (#502).* Specified in §9.7: it lowers what an `Incremental` charges and never touches a `Full`.

### 9.5 Graph Mutation Epoch (#499)

Foundation of the liveness certificate (§9.6), its only reader among the collection decisions.

Let `D` be the set of live dynamic arenas of the domain (full `ArenaId`) and `E` the multiset of counted
`(owner, target)` edges with `owner` in `D`, as traced from the drop registries. A token is `(domain, value)`, both
`>= 1`. There is none while collection is off, before the backward gate opens, or in a transient state; no token never
matches, not even another absent one. Domain ids and values are never reused (exhaustion aborts).

**Guarantee.** Two stable snapshots with equal tokens have equal `D` and equal `E`, multiplicity included. Unequal
tokens prove nothing (false positives are allowed). Equal tokens say nothing about `strong_count`, external roots,
reachability or garbage.

A stable snapshot needs an open gate, no destruction or drain in progress, and a MIR operation boundary. A hook may run
before its physical mutation only because no such snapshot can fall in between.

| Hook | Path | Reports |
| --- | --- | --- |
| H1 | `new_control` | a new dynamic arena |
| H2 | `destroy_control`, `destroy_set` | a dynamic arena leaving `D` |
| H3 | `judge_lease` (from `create_lease` for handles, `attribute_lease` for roots) | a lease with a dynamic owner (includes strong and hidden roots) |
| H4 | `register_glue` | `StrongRoot`, `RefSlot`, `BufRefs`, `Enum` of a dynamic owner (covers `BufGrow`/`SegGrow`) |
| H5 | `store` | a counted handle of a dynamic owner replaced by an uncounted one |
| H6 | `bork_ref_drop`, `move_ref` | any counted release or move out of a slot; the owner is unknown (by-value drops of in-flight handles are not edges) |
| H7 | `run_drops` | `Enum` and `Opaque` callbacks of an owner outside `D` (an owner in `D` is covered by H2) |

One exception to H6: the runtime's own `RefSlot`/`BufRefs` glue of an owner outside `D` reports nothing, because those
leases are not in `E`. A destroyed target is still reported by H2. Generated code moves a managed handle out of a slot
only through `bork_ref_move_out` (`SlotTake` included).

**Maintenance rule.** Every new path that can change `D` or `E` needs a hook and a regression test; `debug-runtime`
re-traces the graph before each collection and aborts if it differs under an unchanged token.

**Telemetry (#499 PR 2).** With `BORK_ARENA_STATS`, a snapshot marker or timing on, an active domain also counts, in
O(1) state, the invalidations per hook and, for every real analysis, whether it started from the same token as the
previous one (`Skipped`/`Deferred` polls are not analyses; the token is taken before `destroy_set`). With timing on it
adds `stable_ns`/`observed_ns`: an interval opens when a collection ends and closes at the next reported change, so it
is a lower bound of recognised stability, neither the true share of unchanged topology nor the availability of any
certificate. One line per marker and at exit, never in Off:
`bork gc epoch: at= epoch=N|none invalidations= gate_activations= invalidations_{create,destroy,attribute,register,store,move_drop,callback}= unchanged_analyses= comparable_analyses= missing_tokens= stable_ns=N|none observed_ns=N|none`.
`epoch == invalidations + gate_activations` and the seven causes sum to `invalidations`. None of this is read by any
collection decision, and an unchanged analysis alone was **not** shown to be skippable.

An unchanged token never justifies skipping an analysis by itself: §9.6 states what else is needed.

### 9.6 Liveness certificate (R-Memo, #500)

R-pure and R-hybrid only. A stable, live graph need not be analysed again: a *certificate* taken from one real analysis
settles later generations as empty collections (*certified no-op*).

**Certificate.** Taken at a stable point `t0`. It holds the token `τ0` (§9.5), the fact `Garbage(D) = ∅`, and
`base(v) = rc_0(v)` for every `v ∈ D`. `base` is stored sparsely: a map holds only arenas whose `rc` differs from it, so a
missing entry means `rc(v) = base(v)`.

**Theorem C.** Let all of D be live at `t0`, let a stable `t1` have the token `τ0`, and let `rc_1(v) >= base(v)` for every
`v ∈ D`. Then `Garbage(D, t1) = ∅`.
*Proof.* Live arenas are never garbage of S = D (Safety Lemma, §8.2), so D live at `t0` means `Reachable_0(D) = D`. Equal tokens mean equal D and equal E with multiplicity (§9.5), so `internal_1 = internal_0` and
`external_1(v) = rc_1(v) - internal_1(v) >= rc_0(v) - internal_0(v) = external_0(v)`. Hence
`BoundaryRoots_0 ⊆ BoundaryRoots_1`. Reachability over the same edges is monotone in its roots, so
`D = Reachable_0(D) ⊆ Reachable_1(D)`. ∎

Only the two stable points matter. A count that dips below its base and returns (3 → 2 → 3) does not break the premise, and
neither does the identity of the external leases.

**When it may be taken.** Only after a real analysis that found no garbage, with a stable token read before the analysis (an
analysis changes no count and no edge), from the tracked poll (§8.4), without `EAGER`, for the causes Active, Pressure and
PressureEmpty.

- *After `Full`.* `S = D`, so `Garbage(D) = ∅` directly (Precision Lemma, §8.3).
- *After `Incremental`.* `take_work` detaches the whole buffer, and only ids that left D are dropped from it. By CI and
  Theorem R (§9.2) `Garbage(S) = ResidualGarbage`, so `Garbage(S) = ∅` means `ResidualGarbage = ∅`: no
  dead arena is left in all of D although only S was visited, and `Garbage(D) = D − Live = ∅` (Precision Lemma). An empty batch is the case `S = ∅`: CI alone gives `ResidualGarbage = ∅`.
- *After a pruned `Incremental` (§9.7).* Lemma P keeps CI for the remaining batch, so Theorem R holds for it as for a
  whole one and an analysis without garbage certifies. A generation settled by pruning alone ran no analysis and takes no
  certificate.
- *After a truncated `Incremental` (§9.7, #502).* It visits fewer arenas, but its batch is whole. Theorem F gives `Garbage(D) = ∅` from an empty result, and Corollary F5 the certificate.
- Any other batch that is cut short does not satisfy Theorem R and MUST NOT certify without a proof of its own.

**Invariants.**

- *RC-COVERAGE.* Every change of `strong_count` of a member of D while a certificate is valid is either noted with its
  value before and after, or changes the token.
- *GRAPH-COVERAGE.* Every change of D or E changes the token (§9.5). H3 and H5 judge the *owner argument* of a store while E
  is traced from the *registry* owner, so generated code MUST pass the arena the slot is registered in; `debug-runtime`
  checks it (TE+: `bind_handle` against `check_handles`). Compilers before #500 broke this for a `var` that views an
  object's array (`var a = h.items` then `a[0] = r`, directly or from a closure): the edge changed under the binding's
  lexical arena and an unchanged token. #500 rejects such a store (`borrowed-store-escapes`),
  also when the view is taken in one function and stored through in another: what a closure does with an array it captures
  by address is applied to the captured variable, nested closures included. No other way carries a view across a function:
  parameters are immutable, a store through `&rw` is rejected, a returned array and a `move` capture are copies. They also gave a store of a
  `move` closure into its own captures the arena of the call; the environment now records its arena and is the owner.
- *DOMAIN-COMPAT.* Both hold for all code that ran in the domain since `t0`, not only for the caller of the poll.
- `below` is exactly the number of arenas with `rc < base`. A hit needs a current token, no overflow and `below = 0`.
- A certified no-op never moves `base`. Rebasing at 3 → 4 would turn the return to 3 into a false deficit, and taking the
  minimum of two bases may describe a state that was never proven live.
- Losing a certificate touches no candidate, generation, pressure or `full_requested`.
- A certificate never selects an arena for destruction; it only replaces an analysis whose result is known to be empty.

**RC-COVERAGE audit.** `strong_count` is written in three places.

| Path | Write | Covered by |
| --- | --- | --- |
| `new_control` | initial 0 or 1 | H1 (dynamic arenas) |
| `create_ref`, `clone_same_owner`, `observe`, raw retain, weak upgrade, `rehome` pin, hidden root | `retain_strong_internal` | noted after the increment |
| `drop_ref_value`, slot, buffer and enum drops, `release_observation`, raw release, strong-root drop, `rehome` unpin; `RefSlot`/`BufRefs` of a lexical owner, which report no epoch | `release_strong_internal`, result > 0, target Alive | noted in the E1 block. A certificate implies an open gate and mode != Off, so E1's conditions hold whenever one exists |
| any release to 0 | `release_strong_internal` → `destroy_control` | H2, before the call returns; a poll in between is blocked |
| release on a `Destroying` or `Dead` target | `release_strong_internal` | the target left D: H2 |

The hook does not depend on whether E1 accepted the candidate.

**DOMAIN-COMPAT.** `bork build` links exactly one object, generated by one compiler, with one runtime archive, and the
language has no foreign functions, so all code that mutates a domain comes from the compiler that emitted its polls. The
symbol it calls therefore speaks for the whole domain. The ordinary poll never takes a certificate and drops an existing
one; so do forced and `EAGER` collections, which always run the real analysis. Embedding a runtime with other mutating
code is outside this model.

**Consumption.** The trigger decides first and is unchanged (P1-P3). On a hit the whole buffer, `full_requested`, the
pressure counters and the generation stamp are consumed as by an empty collection. CI is preserved because
`ResidualGarbage = ∅`. An arena that dies later does so through a new release or a new edge, which either breaks the
certificate or is noted, and which publishes its own event (E1/E2). P4 and P5 hold as before: destruction changes the
token, so a generation created by `destroy_set` is never settled by an older certificate.

**Bounds.** At most `CERT_DELTA_CAP = 1024` arenas may differ from their base; one more drops the certificate until the
next real analysis (*overflow*), and a later decrease does not restore it. The check is O(1); consuming a generation costs
the release of its buffer.

**When it is worth taking.** Taking a certificate is optional, so skipping one is always sound. After 8 in a row without a
hit, one is taken only if the graph is the one the previous analysis saw, or at every 16th analysis; a hit resets this. A
program that changes the graph between all polls then does not pay for tracking, and one that comes to rest pays one more
analysis. Such an analysis counts as `miss_none` for the next generation.

**Limits.** `rc >= base` is sufficient, not necessary: a graph that stays live with a lower count is analysed again and
gets a new base. Full `ArenaId`s must stay unique for the life of a domain.

**Additive changes (#507, rejected).** Adding edges makes no garbage by itself, so a certificate could survive it if every arena
that had a root still has one and every new arena has one. With counts alone this settles almost nothing, because building a
graph moves roots:

- *A list built through one variable* (`val c = Node(prev)`, then `prev = c`). At each step the old node trades its only root for
  an edge from the new one: `rc` is unchanged, `internal` is one higher, `external` one lower.
- *A node put into a container that lives in D.* Its root ends with the insertion and only the container holds it.

Both nodes stay live over a path. Counts cannot show that: the arenas of a dead pair have the same counts. The release of the
old root is no change of E either, so the share of additive epoch hooks (all of them while the list grows) says nothing.
`base` MUST move with every added edge, or an edge hides the lost root: `docs/mir/data/507/unshifted_base.bork` builds a dead
pair whose counts never fall below an unmoved base. Measurements: `docs/mir/adaptive-benchmark.md`, #507.

**Verification.** Test and `debug-runtime` builds run a `Full` analysis before every R collection: a certified no-op must
match an empty set, a real analysis the identical set of ids, else the process aborts before anything is destroyed. The
release archive contains none of this.

**Telemetry.** One line per marker and at exit, R policies only: `bork gc memo: at= certified_noop= noop_active=
noop_pressure= noop_pressure_empty= miss_none= miss_epoch= miss_below= miss_overflow= miss_legacy= certified_ns=N|none
certified_max_ns=N|none`. A certified no-op is neither a collection nor an analysis, so
`counted_polls = collections - cause_forced + certified_noop + deferred` (plus the pruned generations of §9.7) and
`collections - cause_forced - cause_eager = Σ miss_*`.

### 9.7 Candidate pruning and closure truncation by a proven root (#501, #511, #512, #502)

R-pure and R-hybrid only, at the tracked poll. A candidate that some lease from outside D holds is live; it needs no graph.

**Definitions.** D and E as in §9.5, at a stable safepoint. For `v ∈ D`: `S(v) = strong_count`; `I(v)` = the counted leases on
`v` whose owner is in D, with multiplicity (`internal_D(v)`, §8.1; the unit is a lease, not a slot or an arena pair);
`E(v) = S(v) − I(v)`. There is no third part: by I3 every count is a lease, and by TE+ every lease of an owner in D is
traced. `E(v)` counts the leases of the domain root, lexical arenas, temporaries, handles in flight and observations. Each of
them is a root (§5.1), and no owner is being destroyed at a stable safepoint. `U(v) = internal_max` is a stored bound.

**Invariant INTERNAL-MAX.** `U(v) >= I(v)`, or `U(v)` is *unknown*.

**Lemma W (witness).** `S(v) > U(v) >= I(v)` implies `E(v) > 0`, so `v` is live. `S(v) <= U(v)` implies nothing.

**Lemma P (pruning).** If CI holds and `v` is live, CI holds without the candidate `v`.
*Proof.* Let `g ∈ ResidualGarbage`. By CI some candidate `s` reaches `g`. If `s` were live, `g` would be live. So `s ≠ v`, and
`s` still covers `g`. ∎ This holds for any number of live candidates, and for SCCs shared between candidates.

*Consequences.* (1) By Theorem R the remaining batch yields the same garbage set. The analysis is unchanged: a lease of an
arena that is no longer visited is simply not subtracted, which is the case the Safety Lemma covers. (2) If no candidate is
left, `ResidualGarbage = ∅` and the generation is consumed as an empty collection. (3) The proof is about this safepoint only.
Losing the last root later is a release (E1), or an internalization without a count change (E2); both buffer a new
candidate, so the arena is judged again at the safepoint where it would have been without pruning. (4) A wrong witness would
leak a dead cycle; it can never destroy a live arena.

**Maintaining the bound.** A `u32` in the padding of `ArenaControl` (64 bytes as before), kept under the R
policies from the start, so nothing has to be rebuilt when the gate opens. `u32::MAX` is *unknown*: reached by saturation or
by an underflow, never left, never pruned. Off and `tracing` create every arena unknown.

| Operation | Change of I | Change of U |
| --- | --- | --- |
| `new_control` | 0 | 0 |
| `store` of a counted handle, owner in D | +1 on the new target | +1 |
| `store` over a counted handle, owner in D | −1 on the old target | −1; before the gate 0 if the new handle is uncounted (the owner is not looked up) |
| `register_glue` (`StrongRoot`, `RefSlot`, `BufRefs`, `Enum`), owner in D: strong and hidden roots, E2 | +1 per traced lease | +1 per traced lease, except the one the last `store` counted |
| destruction of an owner in D | −1 per lease | −1 for `RefSlot`, `BufRefs`, `StrongRoot`; 0 for `Enum` and `Opaque` |
| `bork_ref_drop`, `bork_ref_move*` | −1 or 0 (owner unknown) | 0 |
| create, clone, rehome into a temporary, observation, raw retain and release | 0 (in flight: external) | 0 |
| any operation of an owner outside D | 0 | 0 |
| `BufGrow`, `SegGrow` (register the empty buffer, then move within one owner) | 0 | 0 |

- *Every +1 of I has a +1 of U.* An edge enters E only when a registered slot receives a handle (`store`) or when a slot that
  holds one is registered. The attribution (`judge_lease`) is deliberately not the place: `rehome` followed by `store` attributes the same
  edge twice, the first time for a handle in flight.
- *One lease, counted once.* A fresh field is stored and then registered. The domain remembers the last lease `store` counted
  as the key `(owner, slot, target)`; the registration of exactly that one counts nothing (Lemma K). Other payloads of the same
  `Enum` are counted again: too high, hence safe.
- *Every −1 of U removes a counted lease.* It is applied only where the owner is known to be in D.
- *Membership.* The mode of an arena is fixed when it is created, so an owner never enters D with leases it already had. An
  owner leaves D when it is destroyed; its leases then leave I at once and U later or never.
- *Observation.* The runtime state is thread-local and one domain collects. Both numbers are read under the same borrow at a
  stable safepoint, so no lock or atomic is needed.

**Lemma K (the skipped count).** Let `J(v)` be the number of counted handles and roots on `v` that lie where a `store` with an owner in D
put them, or in a place a registry entry of an owner in D covers. `I(v)` counts only the second kind, so `J(v) >= I(v)`. Then
`U(v) >= J(v)` always holds, and while the key names a target `t` whose stored lease is no longer in its slot, `U(t) >= J(t) + 1`.
*Proof*, by operations.

- *`store`*: J and U of the new target both grow by one, and the key names that lease. The old lease leaves J; U falls by one or not at
  all. If U falls and the old target is the key's, the key is cleared.
- *Registration that matches the key.* Either the slot still holds the stored lease, which is in J already, so J does not change. Or that
  lease was moved or dropped by address, which took one from J and nothing from U; the slot now holds another handle on the
  same target, J grows by one, and the spare count pays for it. The key is cleared, so it pays once.
- *Any other registration* counts each lease it adds to J, and clears the key.
- *`move_ref`, `bork_ref_drop`, `Enum` glue*: J falls or stays, U stays. If the lease was the key's, this is the spare count.
- *A decrement of U* happens only in `store` and for a dying owner in D, for a lease that is in J at that moment, so both fall. It clears a key
  with the same target. Without that, `store t; store none; adopt t; register` would skip a count that is gone.
- *`BufGrow`, `SegGrow`*: the new buffer is registered empty, which clears the key; the handles then move between two places of one owner,
  and J does not change.
- *Create, clone, `rehome`*: a handle in flight is not in J and sets no key.
- *Destruction and reuse.* A token is an `ArenaId`, never reused, so a key of a dead owner or target matches nothing. A block with a
  registered slot does not return to the free list while its entry exists.
- *Safepoints*: the poll changes neither U, J nor the key. None falls between a store and the registration of its slot anyway: TE+
  would report the stored lease as untraced. ∎

*Two assumptions*, both older contracts of the slot protocol that the MIR lease verifier (`src/mir/lease.rs`) enforces before any code
is emitted:

1. *A slot has at most one registry entry* (§7.1). A second entry for the key's slot would add to I and be skipped. The same mistake would
   release the lease twice. Rejected as "registered for release twice"; under `debug-runtime` TE+ finds it, because the trace reports the
   slot twice and the ledger once.
2. *A counted handle that `store` overwrites was put there by `store` or is covered by an entry*, so it is in J. No handle is written bitwise into a slot of
   another owner (§5.5). A `fresh` store zeroes its slot, which must be "proven to hit an empty slot"; any other store needs a slot whose release is
   "registered on every path". Object fields, array elements and buffers are registered where they are built.

The order of store and registration is no assumption: it only decides how often the key helps.

**Propagation inside the batch (#511).** A list built through one variable gives each old node up to the next one: the old node is live
only through the new one, and both are candidates. Edges out of a proven candidate therefore prove more of the batch.

Let `B` be the candidates still in D and `R = { v ∈ B | S(v) > U(v) }`. `P` starts as `R`. While the scan runs, `v ∈ B` joins `P` if some
`u ∈ P` has a traced edge `u → v`. An arena in state `Alive` is not thereby live: it may be residual garbage. Only membership in `P` is a proof.

**Lemma B (propagation).** Every arena of `P` is live.
*Proof*, by induction on the order of joining. An arena of `R` is live by Lemma W. If `u` is live and `u → v` is traced, then by TE (§7.1) it is a
counted lease that `u` holds now, so the path from a root to `u` extends to `v`. Counts and edges are read under one borrow at a stable safepoint
(§8.4), and tracing changes neither, so no edge used in the proof is gone when the proof is used. ∎

*Consequences.*

1. *Stopping early.* The induction holds for every prefix of the scan. Running out of budget or passing over an entry can only make `P` smaller.
2. *Same garbage.* By Lemma P, applied to all of `P`, CI holds for `B − P`, and by Theorem R its analysis finds all residual garbage. The analysis
   itself, its internal counts and its boundary roots are unchanged. If `B − P = ∅`, then `ResidualGarbage = ∅` and the generation is consumed as an
   empty collection. It takes no certificate, as no analysis ran; a partly pruned batch may certify as before (§9.6).
3. *Losing a root later.* The proof is not kept, and no arena is marked live. After pruning CI holds, and steps 2-7 of §9.2 preserve it from any state in
   which it holds. So it does not matter why a candidate left the buffer, and a dead arena is found at the safepoint where it would have been.
4. *Direction of an error.* A missing proof costs an analysis. A wrong one would leak; it could never destroy a live arena.

The scan never passes through an arena outside `B`, even a live one: that would be a search of the graph, which is what pruning avoids. The one edge the owner hint names is
looked up, not searched for.

*Budget.* The scan runs only if `B` has both a proven candidate (a rooted one, or the target of a hint, below) and `N0 >= 1` without a root. It may spend `64 + 32 * N0` units. A unit is one registry entry looked
at or one slot read, empty, uncounted and useless ones included: an entry costs 1, a buffer `max(1, cap)`. The price is known and paid before the entry is
traced. An entry that costs more than what is left is passed over for one unit. Generated `Enum` glue can neither be priced nor interrupted from
the outside, so an `Enum` entry costs one unit and is never traced; what only an enum holds goes to the analysis.

- *Per generation.* Each arena is proven and scanned at most once, so the additional structural work is at most `64 + 32 * N0` units and `|B|` moves, with
  the direct pruning `O(|B| + 64 + 32 * N0)` expected (hash lookups). A batch above the soft cap is `Full`, so `N0 <= 1023` and no scan exceeds 32,800 units.
- *Against the analysis.* The analysis it tries to avoid visits at least the `N0` arenas.
- *Amortized.* `64 + 32 * N0 <= 96 * N0`. A candidate enters the buffer only by an E1 or E2 event, further events of a buffered candidate add nothing, and
  pruning is always followed by the consumption of the whole buffer. A deferred or blocked poll does not prune, and events of a destruction go to the next
  buffer. So each entry is counted in one `N0`, and all scans of a program cost at most 96 units per accepted event, whatever the size of the graph.
- This bounds steps, not time: cache misses and lookups are measured, not proven. The constants are empirical (`docs/mir/adaptive-benchmark.md`).

*Buffer.* The proven candidates are kept as a prefix of the buffer's own vector, which is also the queue of the scan, so nothing is allocated. Each identifier
stays in it once and its index stays exact. The order of a batch has no meaning: neither does the order in which an analysis reports or destroys its set.

**Owner hint (#512).** A `Vec` in a dynamic arena gives the propagation nothing to start from: the holder is live but is no candidate, and the new element has no
root of its own once its variable is gone. The domain therefore remembers one place where an edge onto a candidate was last seen.

- *Hint* `h = (u, s, v)`: owner, slot address, target. It is a guess and has **no invariant**: any value is allowed at any time. It is no root and no lease, and it is
  independent of the key of Lemma K, whose contract does not change.
- *VerifiedEdge*: an edge `u -> v` of E shown to exist at this safepoint.
- *LiveWitness*: a VerifiedEdge whose owner is proven live without the hint. Only a LiveWitness prunes.

*Verification*, at the stable safepoint, under the borrow of the pruning, in this order; the first failure is a miss:

1. `v` is a candidate in D that is not proven yet (otherwise there is no attempt, and nothing is paid);
2. the domain's table has `u`, `Alive` and dynamic;
3. `S(u) > U(u)` (so far `P` holds direct roots only, so this is also what membership in `P` means);
4. one of the 32 newest entries of `u`'s registry *covers* `s`: a `RefSlot` whose value is `s`, or a `BufRefs` with `s = ptr + i * size_of(handle)` for some `0 <= i < cap`;
5. only now `s` is read: it holds a counted handle whose target is `v`.

**Lemma H (verified edge).** Steps 2, 4 and 5 give `u -> v ∈ E` now.
*Proof.* (a) *The read is defined.* An entry is added by `register_glue` and removed only by `run_drops`, after its arena left `Alive`. So the covering entry describes an initialized value: the slot of a
`RefSlot`, or a buffer whose `cap` slots were zeroed when it was allocated, before it was registered. A block with a registered slot is not freed while the entry exists (table below). (b) *The trace visits `s`*: it visits exactly the
address of a `RefSlot` and `ptr + i` for all `i < cap` of a `BufRefs`. (c) Step 5 uses `counted_edge`, the trace's own classification. So the trace of `u` reports `(s, v)`, and by TE (§7.1) that is a counted lease
of `u`. ∎ How `s` was written, moved, dropped or reused since the hint was recorded does not occur in the proof. A stale hint misses, or finds an edge that really exists.

**Lemma H' (live witness).** With step 3, `v` is live and may join `P`.
*Proof.* `u` is live by Lemma W. The edge of Lemma H is the inductive step of Lemma B, read under the same borrow. ∎ So consequences 1-4 above hold for the enlarged `P`: CI, the garbage set and the
safepoint of reclamation are those of an analysis. A cycle of hints proves nothing: one step is taken, and its end must have a root. `Alive`, a positive count or the hint itself are never a proof.

*The logical range* of a buffer is the range the trace covers, `[ptr, ptr + cap)` of the header, not the length of the `Vec`: slots past the length are `None`, since `slotTake` and `slotDrop` clear them.

*Representations.* A kind that cannot be checked is a miss without a read.

| Entry | Slot memory | Hint |
| --- | --- | --- |
| `RefSlot` (object fields, array elements, closure captures) | in the arena, never freed before it | address compared, then read |
| `BufRefs` (`Vec`; each segment of `SegVec`) | `buf_grow` frees only buffers without handles, which have no entry; an outgrown buffer of handles is zeroed and kept | range and alignment, then read |
| `Enum` | live fields depend on the tag, known to generated glue only; a changed variant is a new object | miss |
| `StrongRoot`, hidden roots | no slot; the value is an arena token, not an address | miss, never recorded |
| `Opaque`, `Observation` | trace nothing | miss |

| Change after recording | Effect |
| --- | --- |
| `pop`, `clear`, `move_ref`, `bork_ref_drop`, store of `None` | the slot is `None`: miss |
| another target stored in the slot | target differs: miss |
| `BufGrow` | the outgrown slot is `None`: miss, although the edge lives on in the new buffer |
| one of two parallel edges dropped | the other does not matter: only `s` is read, and it is a lease of its own |
| owner destroyed | not `Alive` or absent: miss. `ArenaId`s are never reused, so reused memory is never reached through it |
| owner lost its last root | step 3 fails: miss |

*Domain.* The hint is a field of the runtime state, which is thread-local, and is resolved in that state's own table.

*Recording.* `store` of a counted handle with an owner in D records the hint, unless the target's bound is unknown (Off, `tracing`). One rule: if the hint already names the same target with an *older* owner
(smaller `ArenaId`), it is kept. A container is usually older than the nodes that link to each other, so `p.back = cur` after `push(cur)` does not hide the container. This is a heuristic; correctness does not depend on it. The hint is
cleared only at a safepoint, by a verification that found no edge (steps 2, 4, 5), so that a dead owner does not block newer ones. Nothing is done on release, move, drop, growth, creation or destruction.

*Cost.* One unit for the owner, one per entry looked at, one for the slot: at most `34`, paid from the budget `64 + 32 * N0`, before the scan. An attempt needs `N0 >= 1`, so it is always covered, the bounds per generation and per
event above stand, and the scan has what is left. Finding the entry takes `O(min(entries of u, 32))`: not constant in the registry, but independent of the graph. An owner with more than 32 newer entries is a miss. No allocation, no glue.

*Scan without a direct root.* A LiveWitness starts the scan like a direct root does. If there is neither, nothing is scanned.

*What it does not do.* It serves the *construction* of a graph in a dynamic container. A later change of links between old elements makes candidates whose last store is long past, and those are analysed.

**Poll order.** Trigger, certificate (§9.6), then unless a `Full` is due: direct roots, the owner hint, propagation; analysis of what is left, truncated as above. Forced, `EAGER` and
ordinary polls and `tracing` never prune. No allocation.

**Limits.** A path is recognised only through candidates of the same batch and within the budget, plus the one edge of the hint. An arena held only by an arena that is no candidate, or by
one with too many slots, is otherwise analysed.

**Truncated closure (#502).** *Implemented; acceptance is open (`docs/mir/data/502/m2/`).* Pruning decides which candidates an analysis starts from. This part decides where it stops: at an arena that has a
root of its own. What lies behind such an arena is live and need not be visited. Lemma P does not show this. It removes seeds and leaves the analysis as it is, while here arenas that are *reached* stay unvisited, so leases
are missing from the internal counts, and what the residual counts then mean has to be proven again.

*Definitions*, at a stable safepoint, in the snapshot the analysis reads:

- `K`: the candidates in D that the analysis starts from (the whole batch, less those §9.7 pruned). CI holds for `K`: every arena of `ResidualGarbage` is reached from `K` over E.
- `L = { v ∈ D | S(v) > U(v) }`, the arenas with a *direct* witness. An unknown `U` is never in `L`.
- `F`, the visited set: the least set that contains `K` and with `u ∈ F` and `(u -> v) ∈ E` also `v`, if `v ∈ D − L`. An arena of `K ∩ L` is in `F` as a seed and is visited like any other.
- `E_F`: the leases of E with owner and target in `F`, with multiplicity.
- `internal_F(v)`: the number of leases of `E_F` onto `v`. `residual_F(v) = S(v) − internal_F(v)`.
- `M_F`: what is reached over `E_F` from `{ v ∈ F | residual_F(v) > 0 }`. `Garbage_F = F − M_F`.

The *boundary* is every lease that `E_F` leaves out although one end is in `F`:

| Lease | Counted in `residual_F` | Why this is right |
| --- | --- | --- |
| from `F` to an arena of `L − F` | the target has no residual count | the target is live by Lemma W and is not judged |
| from outside `F` (a cut arena, or one never reached) to `v ∈ F` | stays in `residual_F(v)`, once per lease | either the owner is live and so is `v`, or the owner is dead and `v` is kept too long; F2 excludes the second case |
| from outside D to `v ∈ F` | stays in `residual_F(v)` | a root (§8.1) |

The leases of an owner that was not visited MUST NOT be subtracted, not even when they are known. That is the one mistake here that would destroy live arenas.

**Lemma F1 (safety).** `Garbage_F ∩ Live = ∅`. It needs TE, not CI, and not even that the arenas of `L` are live.
*Proof.* Let `v ∈ F` be live, with a path `r -> ... -> v` in D from an arena `r` that has a lease from outside D. If the whole path lies in `F`, all its leases are in `E_F`, `residual_F(r) >= E(r) > 0`, and `v ∈ M_F`. Otherwise let `w` be the last
arena of the path outside `F` and `w'` its successor, which is in `F`. The lease `w -> w'` is not in `E_F`, so `residual_F(w') > 0`. The rest of the path lies in `F`, so `v ∈ M_F`. ∎ (The Safety Lemma of §8.2 for `S = F`: it holds for every set.)

**Lemma F2 (completeness).** Under TE+ and CI for `K`, `ResidualGarbage ⊆ Garbage_F`.
*Proof.* Let `g ∈ ResidualGarbage`.
(a) *`g` is visited.* By CI a path leads from some `k ∈ K` to `g`. An arena on it that were live would make `g` live. So all of them are dead, none is in `L` (Lemma W), the closure stops at none, and `g ∈ F`.
(b) *Its residual count is zero.* No lease on `g` comes from outside D or from a live owner. So every owner is a dead arena of D, is in `ResidualGarbage`, and by (a) is in `F`. All leases on `g` are in `E_F` with their multiplicity, and TE+ says there are no others.
(c) *It is not marked.* Otherwise a path in `E_F` leads to `g` from some `m` with `residual_F(m) > 0`. An arena that reaches `g` is dead, so `m` is dead, and (b) gives `residual_F(m) = 0`. ∎

**Theorem F.** Under TE+, CI and a whole batch, `Garbage_F = ResidualGarbage`, for `L` and for every subset of the live arenas in its place.
*Proof.* F1 and F2; F2 uses of `L` only that its arenas are live. ∎ With Theorem R: a truncated analysis finds exactly what the full closure finds.

*Cases.*

- *An arena both cut and a candidate.* If it is a seed it is in `F`, whichever edge reaches it first. At a tracked poll pruning has already taken every rooted candidate out, so `K ∩ L = ∅` there;
  the theorem does not rely on it. A pruned candidate is treated like any other arena when an edge reaches it: cut if it has a root of its own, visited if it was proven only by propagation or by the hint.
- *A dead cycle that points at a live graph.* The cycle is visited whole; its leases onto the graph are not subtracted from anything.
- *A cycle or SCC across the boundary.* One arena of it is in `L`, so all of it is live. The part inside `F` is marked: the part outside, or the seed in `L` itself, leaves it a residual count.
- *Reached from the boundary and from a candidate.* It is visited from the candidate, and marked by the lease that was not subtracted.
- *Parallel leases.* Counted singly on both sides; nothing merges them.
- *A root lost since the last poll.* `L` is read now, under the borrow of the analysis. Nothing is kept for the next one.

**Corollary F3 (order).** The dead arenas appear in `F` in the same relative order as in the full closure, so `destroy_set` gets the same sequence.
*Proof.* A dead arena is a seed or is first reached from a dead owner. Seeds have the same order. Dead owners are scanned in their order of joining, each over the same registry; by induction the dead arenas join in the same order, live ones only fall out between them. ∎ This compares two
`Incremental` analyses of one batch. The order has no meaning in the contract (above).

**Corollary F4 (CI, generations, safepoint).** The truncation reads the graph and changes no count, candidate, generation, trigger or pressure. The batch is consumed as before and `ResidualGarbage` is destroyed whole, so CI holds with what `destroy_set` adds to the next generation (§9.2, steps 5 and 7). Triggers never
read what an analysis visited, so under R-pure every poll does what it did, and every arena is reclaimed at the same safepoint.

**Corollary F5 (certificate).** If a truncated analysis at a tracked poll finds nothing, the certificate of §9.6 may be taken from it, with the token read before it.
*Proof.* Theorem C needs three facts about `t0`: all of D was live; the token belongs to that graph; `base` holds the counts of that moment. By Theorem F `Garbage_F = ∅` gives `ResidualGarbage = ∅`, that is `D = Live`: a statement about all of D, although only `F` was visited. The token was read
before the analysis, which changes neither graph nor counts. `base` is stored as differences from the counts at certification and so covers the arenas that were not visited. No other premise of §9.6 mentions the visited set. ∎ Not taking it would cost much: a program that builds a cache of 3000 nodes and reads it 1000 times runs 1001 analyses instead of 2 (rc, 1/0)
(`docs/mir/data/502/m1/`).

**R-hybrid.** `spent` is charged `|F| + |E_F|`, the work that was done; `budget` is still set by a `Full`, which is never truncated. `spent` grows more slowly, so sampled `Full`s run later or not at all. By Theorem R and Theorem F each poll finds the same garbage in either mode, so neither the set nor the safepoint changes; the order inside
one set may, as it does whenever another mode runs. A due `Full` (soft cap or budget) runs as `Full`: it is neither pruned nor truncated. Which polls take a certificate can change with the mode, because pruning is skipped before a due `Full`; each certificate is sound by itself.

*Where it applies.* Only in an `Incremental` of a tracked poll, exactly where pruning may run. The bound `U` counts an edge when `store` is told an owner in D. Code that names a wrong owner (GRAPH-COVERAGE, §9.6) could leave `U < I`, and then `S > U` proves nothing. The ordinary poll makes no promise about its code, so it MUST NOT truncate. `Full`,
forced, `EAGER` collections and `tracing` do not either.

*Premise and its maintenance.* The only premise beyond Theorem R is INTERNAL-MAX, already kept by the table above and Lemma K. There is no new state, hook or invalidation: no operation of the mutator can make a truncation wrong, only the next analysis larger. *Direction of an error:* a wrong bound would hide a dead arena behind the boundary and leak it; by F1 it can never destroy a live one.

*Cost.* Each counted lease read whose target is in D and not yet in `F` is tested once: one lookup of its control block and one comparison. A target that is not cut is visited and needs that lookup anyway; the implementation MUST keep it for the visit, or every visited arena is looked up twice (measured: +10% instructions). A cut target is
tested again for each lease onto it, so tests are bounded by the leases read. `F ⊆ S` and `E_F ⊆ E_S`: no analysis visits more than before.

*What it does not do.* A cache whose nodes are held only by a container in D has no `L` arena among them; each node is live through a path, and the analysis visits it all, as before. The fallback is that ordinary analysis, not a special case.

*What is no longer checked.* An analysis aborts if the trace shows more leases on an arena than its count. In a release build this check now covers `F` only. `debug-runtime` compares every arena of D before each collection, as before.

**Verification.** The `Full` oracle also checks every arena a closure stopped at. Test and `debug-runtime` builds compare every bound with I before each R or T collection, counted from the ledger or, without one,
from the registries. Random sequences over containers compare every step with a run without the hint. The `Full` oracle of §9.6 covers pruned generations. It also requires that no pruned candidate is in the set `Full` would destroy: the
comparison of the results alone would miss a wrong proof if another candidate reaches the same arena.

**Telemetry.** `bork gc prune: at= original_seeds= checked_seeds= pruned_seeds= remaining_seeds= hits= misses= unknown= propagated_seeds=
scanned_units= propagation_generations= propagation_misses= hint_attempts= hint_hits= hint_units= hint_miss_owner_gone=
hint_miss_owner_unproven= hint_miss_not_found= hint_miss_limit= hint_miss_other_target= fully_pruned_batches= noop_active= noop_pressure= resolved_generations= executed_analyses= boundary_tests= boundary_stops= prune_ns=N|none prune_max_ns=N|none`, R policies only. Population:
generations at a tracked poll without a certificate and without a due `Full`. `checked` leaves out candidates that died since
they were buffered; a batch is fully pruned if all checked ones were. `hits` are direct roots only, a verified hint counts in `hint_hits` alone, `pruned = hits + hint_hits + propagated`, and
`propagation_misses` sums `N0` over the scans that ran, so `scanned_units <= 64 * propagation_generations + 32 * propagation_misses`. The bound itself
holds per generation, hint units included; the sums only follow from it. `scanned_units` is the scan alone. `hint_attempts` = `hint_hits` + the five misses, at most one per generation, and
`hint_attempts <= hint_units <= 34 * hint_attempts`. The owner is judged before its registry is searched, so every edge verified is a witness: the misses say why the others were not.
The harness reads these fields since schema 8. `boundary_tests` counts the targets the truncated analyses tested and `boundary_stops` those at which they stopped (schema 9); both are 0 without an executed analysis.
What the sums can show: without a scan, `propagation_misses`, `propagated_seeds` and `scanned_units` are 0; each outcome of a check has its least and most units (a hit or another target 3-34, no entry 1-33, the limit 33, the other two 1);
and `scanned_units + hint_units <= 64 * propagation_generations + 32 * propagation_misses + O`. `O` bounds the hint units spent in generations without a scan, which have no scan budget to share: there a hint either proved the last
candidate (a fully pruned generation) or missed while nothing had a root (an analysed one). That one generation stays within `64 + 32 * N0` is not visible in sums, where an excess can hide behind a cheaper generation: the runtime
derives the scan's budget from what the hint spent, and its tests check every generation. The two times exist only with
timing on. They cover the walk over the batch alone, for settled and for analysed batches. In an analysed batch that time is
also part of `analysis_ns` and of the pause, so it must not be added to them; a settled one is no pause. A pruned generation is no certificate miss, so
`counted_polls = collections - cause_forced + certified_noop + fully_pruned_batches + deferred`.

---

## 10. Destruction engine

### 10.1 Worklist (replaces the recursive `destroy_control`)

```text
Phase(a) ∈ { Alive, Draining, AwaitingChildren, Dead }
pending: VecDeque<Task>;  Task = RunDrops(a) | Finalize(a)

release(t):
    rc(t) -= 1
    if phase(t) ∈ {Draining, AwaitingChildren}: return
    if rc(t) == 0:
        pending.push_back(RunDrops(t))
        if !in_destruction { drain() }
    else if backward_seen && t ∈ D:
        policy.on_decrement_nonzero(t)

drain():
    in_destruction = true
    while let Some(task) = pending.pop_front():
        RunDrops(a):
            phase(a) = Draining
            for e in take(drops(a)).rev(): e.drop()
            pending.push_back(Finalize(a))
        Finalize(a):
            if live_scoped_children(a) > 0: phase(a) = AwaitingChildren; continue
            recycle_payload(a); phase(a) = Dead
            if mode(a) == Scoped:
                p = parent(a); p.live_scoped_children -= 1
                if phase(p) == AwaitingChildren && p.live_scoped_children == 0:
                    pending.push_back(Finalize(p))
            if weak_count(a) == 0: free_control(a)
    assert!(no arena in AwaitingChildren)   // equivalent of "scoped dynamic child outlived its parent"
    in_destruction = false
```

- Stack depth is O(1).
- `bork_arena_pop(L)` returns only after a full `drain`, so for compiled code L is destroyed, just as today.
- The destruction order may differ from today's, which must be checked on the corpus. **[AUDIT A7]**

### 10.2 `destroy_set(G)` — a transaction

| Phase | Action | Requirement |
|---|---|---|
| 0 | `assert!(!in_destruction)`, `in_destruction = true`, `policy.detach(G)` | no reentrancy |
| 1 | ∀a∈G: `phase = Draining`; **metadata pin** (`weak_count += 1`, with `checked_add`) | the control blocks of G stay alive as long as the drops of G may perform a release into them |
| 2 | all drops of G. A release to a target in G only decrements. A target outside G that drops to 0 goes into `external_pending` **without processing** | no interleaving with the external cascade |
| 3 | ∀a∈G: `assert!(rc(a) == 0)`. In ledger mode: no lease with an owner ∈ G | verification |
| 4 | ∀a∈G: `recycle_payload`, `phase = Dead`. Any order, because G ∩ D_sc = ∅ (S1). The control block stays while `weak_count > 0`, so a Weak to a collected arena observes `None` without accessing freed memory | payload after all drops (D1) |
| 5 | remove the pins from phase 1 (may free control blocks), then `drain(external_pending)` (§10.1), `in_destruction = false` | — |

The metadata pin from phase 1 is an implementation mechanism. It is **not** a semantic Weak reference: it is not observable by the program (`weakCount` is not called during destruction, because drop glue contains no user code), it is always accounted for, and it is recorded in the ledger as a separate class.

**Implementation note (#437).** `Draining` is `ArenaState::Destroying`; `AwaitingChildren` is the `awaiting_children` flag plus the `AWAITING` counter. `destroy_set(G)` (`arena/destroy_set.rs`) was reachable only from tests until M6d (#438); the collector now calls it, and it requires `G` to be garbage computed from the current stable snapshot with no mutator activity in between: validation checks identity, state and mode only, it does not prove unreachability. Entry order: no active `RUNTIME` borrow → `IN_DESTRUCTION`/`PENDING`/`AWAITING` (both fatal, so a re-entrant call aborts whatever ids it passes, an empty set included) → empty set (`Ok`, a no-op in a valid stable state that never enters a transaction) → identity validation (`Err`, no mutation). An external target that reaches zero during phase 2 already becomes `Destroying` and leaves the policy then; only its drops are deferred to phase 5. Failure policy: validation errors return `Err`; a violated entry precondition aborts with a marker; any failure after phase 0 aborts through a transaction guard that stays armed until the external drain and the hard checks succeed (the hard checks, including TE+ of the members and every ledger release, hold under `BORK_LEASE_AUDIT=1`: while the transaction runs a release that matches no lease is fatal and audit mode does not turn L0/Conf violations into counters); a panic inside a drop aborts at the `extern "C"` boundary. Pins are a separate pin store in the debug ledger, outside lease cardinality; in release builds the accounting is the balanced `checked_add` / `release_weak_id`.

**Implementation note (#438, M6d: collector activation).** Collection is off by default. `BORK_ADAPTIVE_GC=tracing` selects Policy T, `rc` R-pure and `rc-hybrid` R-hybrid (#392, §9.4); every other value aborts with `bork: gc config:`, and `BORK_ADAPTIVE_GC_EAGER` accepts only `0`/`1`. The configuration is read once per process and copied into the runtime domain. At most one domain per process owns collection (a second one aborts): the global `bork_gc_pending` flag is written only by that owner (`sync_pending_of`), the owner clears it before it releases ownership, and every other domain, including a harness forcing a collection in `Off` mode, never touches it. **Publication (#518).** Whoever changes an input of the flag publishes it: the opening of the gate (E3), a release (E1, pressure), a registration (E2), an allocation that reaches the pressure threshold, and the end of a collection. Attributing and counting a lease changes no input (the certificate is none), so it publishes only when it opens the gate; the debug runtime asserts this before every attribution (`check_published`).

*Pending-work contract (§12.1 "pending work must not be lost").* A set of arenas becomes garbage only when a lease is removed or when an external lease becomes an internal edge. The policy is told about each: **E1** a nonzero decrement of an Alive arena (`release_strong_internal`; this covers handle drops, rehome/store, buffers, enums, observation release and the drops of a collection itself); **E2** an internalization that changes no count (`register_glue` for `StrongRoot`, `RefSlot`, `BufRefs`, `Enum`: `register_strong_root`, adoption of an in-flight handle by a registered slot, registered buffers and enums); **E3** the gate flip, which in Policy T seeds one batch because the flipping lease may close a cycle among arenas that existed before it; R buffers from the flip on and needs no seed (Theorem G2, §7.2). Before the gate every event is ignored (Theorem G). `take_work` takes the whole batch with `mem::take` only after every blocking precondition passed; work generated while the garbage is destroyed accumulates into the next batch. Without E2 a transfer such as `register_strong_root(A, B)` over a settled `B -Back-> A` pair leaves an unreachable cycle that no decrement ever reports: the regression test runs it through ordinary non-EAGER safepoints and a hook-disabled twin proves it fails without the hook.

*Poll.* `bork_gc_poll` and `bork_gc_poll_tracked` (§9.6) return without consuming anything when collection is off or the thread is not the owner, when `RUNTIME` is borrowed (shared or exclusive: probed with `try_borrow_mut`), before the gate, and while `IN_DESTRUCTION`, `PENDING` or `AWAITING` is set (this covers drop glue and `bork_arena_pop`/`bork_arena_reset`, which run through `destroy_control`). Otherwise: under `debug-runtime`, hard TE+ for every Alive arena (`verify_trace_all`, `verify_live_leases` inside a `HardScope`, so also under `BORK_LEASE_AUDIT=1`; `pins_outstanding` counts collector metadata pins, not observation pins, and a live observation is a valid residual root); take_work; `analyze_with(&batch)`; `charge`; `destroy_set`; republish the flag. Any failure after the batch was taken, panics included, aborts (`bork: collector aborted:`). The per-arena checkpoints in `run_drops` (`check_trace` before an arena's drops, `check_owner_empty` after) stay as they are. `force_collect` exists only under `cfg(test)` as a thin wrapper over the same pipeline; there is no public collection API.

*Not in M6d.* R-pure/R-hybrid (added by #392, §9.4), SmallArena (#393), the pressure/progress/active triggers (#394). *Language-level obligations:* T1 windows around a safepoint and the observation lifecycle O1 stay static verifier obligations (they cannot be checked at run time in release). Executable adaptive `Ref<T>` is public since #443/#450: the 39 level-C fixtures (#481: six Vec/SegVec growth-across-call fixtures) in `programs/build/adaptive_refs/` execute through the public build on the release and debug runtimes across Off / pending-driven `tracing` / `tracing`+EAGER (matrix report `docs/superpowers/plans/2026-12-17-481-matrix-report.md`), and the mandatory §11.3 C scenarios (unrooted cycle collected, Weak behind a loop backedge, upgrade in a guard during collection, ...) are executed by that corpus and the timing/mutation harnesses (`tests/adaptive_refs.rs`, `adaptive_timing.rs`, `adaptive_mutations.rs`, `adaptive_shapes.rs`, `executable_gate`, `generated_safepoint`, `safepoint_gate`, `mir_build`, `adaptive_publication`; obligation-to-run map: `docs/superpowers/plans/2026-12-14-450-443-acceptance-map.md`). The #403 Weak-behind-backedge run is `weak_behind_loop_backedge.bork`: the collecting loop latch is the only poll between the root drop and the observations; after the loop the same Weak is read directly through independent `Eq`, `if val` (`observe`) and `IsNone` (`?:`) observations, with executable MIR ordering asserted and a latch-poll-only LLVM mutation proof (`adaptive_timing::the_latch_poll_decides_when_the_weak_behind_the_backedge_expires`); no `Rehome`/conversion normalizes the Weak before those reads. The 10⁶-chain worklist case is covered at runtime level (`lease_oracle::long_chain_is_destroyed_without_recursion`), not as a Bork language program. Honest remaining limits: SmallArena done (#393; A6 partial), adaptive triggers (#394), no public collection API, no concurrent/thread-safe collection, no performance claim, no universal verifier completeness. The five executable-gate precision cases of #440 (field-owner facts across calls, per-iteration object identity at a repeated allocation site, transitive buffer summaries, same-index fields of different classes, nested class-field paths) are implemented, each with paired negative controls; final independent acceptance is pending review of the PR, and cases 3-5 have in-process verifier/emission evidence only (the public CLI still rejects their `unsafe` fixtures) (evidence: `docs/superpowers/plans/2026-12-14-440-evidence.md`). The representation behind them: a field storage key's alias class is its terminal declaring monomorphized class plus field index, and the exact access path is used only for revival bookkeeping (a store revives its exact single-step field; a later write drops only the revivals of the alias classes it may replace, an unknown destination drops all; nested places are never revived); the call effect summary is one fail-closed allowlist boolean per callee; `oid` is a must-fact naming the newest instance of a site on a path. Remaining conservative limits: the effect summary is per callee (a callee that writes any class field of any object, a fresh callee-owned object included, drops the caller's field-owner facts; unknown, external, closure, duplicate-name and recursive callees are impure; no per-argument precision); fields with the same terminal class and index always alias across objects and paths (no object-sensitive analysis); buffer summaries exclude recursive, duplicate-name and unknown callees; enum payload, `Some` and array-element projections keep the any-field-dead fallback; revival of nested places is deferred. Historical scope note: before #450 the capability gate was in place and none of these scenarios had been executed.

**Invariants D1–D4:**

- D1: the payload is reclaimed only after all drops of its arena;
- D2: the control block stays alive as long as a release into it is possible and as long as a Weak exists; the payload and the metadata are freed at different moments;
- D3: no collection and no `destroy_set` while `in_destruction`;
- D4: drop glue contains no `CollectionSafepoint`.

---
## 11. Verification

### 11.1 Debug lease ledger (`debug-runtime`)

```rust
struct DebugLease { id: LeaseId, owner: LeaseOwner, target: ArenaId, class: LeaseClass }
```

- Every `retain_strong` or pin gets a `LeaseId` at the attribution point. `Transfer` updates the owner, `release` removes the entry.
- At every safepoint in test mode we compare the **multisets** `Enum(D)` and `{l ∈ ledger | owner ∈ D}` (TE+). The assertion `trial ≥ 0` is not enough.
- L0, I1, I5′, Conf (temporaries released before scope finalization) and O1 are also checked.
- The ledger does not exist in the release runtime.

### 11.2 `BORK_LEASE_AUDIT=1`

Counters: `ordered_leases`, `adaptive_backward_leases`, `hidden_backward_leases`, `external_leases`, `observation_pins`, `self_lease_attempts`, `scoped_escape_attempts`. In audit mode the L0 and Conf assertions report instead of aborting.

**Status (#385, `debug-runtime`).** The ledger gives a `LeaseId` to the initial count of a dynamic arena (it moves to the owner at `RegisterStrongRoot`), hidden roots, Strong `Ref` creation and clone, observation pins, Weak-upgrade temporaries in `rehome`, raw `retain_strong` and raw `weak_upgrade`; a raw `release_strong` may only consume the caller's own counts (`Initial`, raw `Retain`) and otherwise counts `unmatched_release`; every release removes one. `Enum(owner)` (the StrongRoot drop entries) is compared with the ledger when an arena's drops run, and `verify_live` checks that the ledger cardinality per arena equals `strong_count` at teardown and, in audit mode, at the end of each outermost destruction. Audit mode also prints `unmatched_release`, `live_mismatch`, `invariant_aborts` and `outstanding`; I1/I5' still abort, but print `BORK_LEASE_AUDIT violation <name>` first.

**Status (#389, `debug-runtime`).** Handle ownership is exact without growing `RefHandle`: a `Handle` lease is in flight (no owner, no slot) until `store` binds it to `(slot, DynamicOwner)`; a release through a slot removes exactly the lease stored there; `bork_ref_move*` unbinds it (`SlotTake` goes through `bork_ref_move_out`); `bufGrow` re-keys the range (`bork_debug_lease_relocate`); `bork_arena_register_ref_drop(owner, slot)` itself adopts the slot's handle for `owner` (a stored handle is already bound and its owner must agree; a local handle moved bitwise into its slot becomes `owner`'s lease), from its call arguments only, never from the registry; the slot must be initialized. The `unbind` and `relocate` hooks are emitted only by debug codegen. Registry entries carry a `GlueKind` (`RefSlot`, `BufRefs`, `StrongRoot`, `Observation`, `Enum` with codegen trace glue; `VecRefs` and `Closure` are reserved: `Vec` is built on `Buf` and a closure registers one `RefSlot` per capture, so every counted slot has exactly one entry). `trace` is read-only and yields `(slot, target)`. TE+ compares it with the ledger per owner when an arena's drops run, and after the drops ran the owner must hold no lease (before its payload is reclaimed: a correct trace with incomplete drop glue is caught), at runtime teardown for every still-Alive arena (cycles included), and through `bork_debug_verify_te_plus` for tests. `bork_arena_register_drop` registers an `Opaque` entry that traces nothing, so it cannot hide a lease. The runtime picks the release procedure from the kind (RefSlot, BufRefs), and the generic `bork_arena_register_glue` accepts only BufRefs and Enum; the other kinds use their dedicated entry points or are reserved. Not covered: leases protected by #414 (statically verified, no runtime representation) and safepoints (M5, #390).

**A8 result** (`programs_corpus_lease_audit`, `programs/build/**` on the debug runtime, exit codes and stdout checked, a complete report required from every program that is expected to exit 0: 414 programs audited; the 13 `*_aborts` programs end by SIGABRT, never reach teardown and cannot be audited, they are listed by the test and any violation line from them still fails it): ordered 56, external 16491, observation pins 313, hidden backward **0**, adaptive backward 0, self-lease 0, scoped escape 0, mismatches 0, unowned handles 0 (#389 re-run). This is empirical evidence for D3, not a proof of acyclicity: D3 stays an outstanding owner decision.

### 11.3 Three levels of tests

- **A — graph oracle:** an independent model (nodes = arenas, edges = leases with an owner, explicit roots, operations `Acquire/Release/Transfer/Clone`, observation, hidden lease, random destruction order). After every step we check CI. After `collect` we compare against reachability.
- **B — runtime differential tests:** the same sequence of operations through T (reference), R-pure and R-hybrid. After `force_collect` the set of live arenas of each runtime MUST equal reachability in its own graph and roots. The sets of different runtimes must be equal only if their observation results agreed. Observations before a collection may legitimately differ (§3.5). Mode `BORK_ADAPTIVE_GC_EAGER=1` runs a collection at every safepoint.
- **C — Bork programs:** parent/child, cache graphs, cycles, large groups, containers (`Vec`/`Buf`/`SegVec` with `Ref`), enums, closures, generics, Weak upgrade, the whole existing `programs/build/**` corpus (0% `Ref`).

Mandatory cases: the examples of §3.4, the cycle `A -Back→ B -Strong→ C -Strong→ A` with a root only to C, a chain of 10⁶ (worklist), an upgrade in a guard during a collection, a live Weak behind a loop backedge pointing at a cycle with no root (the collection collects the cycle, after which `if val` gives `None`, and `IsNone` and `Eq` work without UAF), the conversions of §3.3 (including an expired Weak and a generic), an attempt to publish a scoped value (expected compile error or placement change), double observation cleanup (O1).

---

## 12. Rollout plan

| Step | Scope | Dependencies | Independent of Ref |
|---|---|---|---|
| **M0** | Acceptance of the RFC and decisions D1–D8 | — | — |
| **M1** | Graph oracle + generator (§11.3 A) | M0 | yes |
| **M2** | Runtime hardening: worklist (§10.1), consuming O1, owner attribution, L0/I1/Conf assertions, gate, `BORK_LEASE_AUDIT`, ledger | — | **yes** |
| **M3** | `Ref<T>`: typeck, P1′/P3 in the planner, `adaptive` in MIR, entrypoints, `RefKind::Back`, `validate_adaptive_target` | M2, **Type System Project #8** | — |
| **M4** | Trace glue (glue kinds in the registry), TE+ verification on the corpus | M2 | yes (#389) |
| **M5** | `CollectionSafepoint` + SP verifier + `bork_gc_poll` | M3 | — |
| **M6** | Policy T + `destroy_set` + `force_collect` + EAGER — **end of the minimal safe MVP** | M4, M5 | — |
| M7 | Policy R-pure (generations, overflow → full), R-hybrid | M6 | — |
| M8 | SmallArena + compact `ArenaControl` in `HashMap` (scope note in #393) | — (in parallel) | **yes** |
| M9 | Triggers (pressure / progress / active drain), benchmarks (§13) | M7, M8 | — |
| M10 | Static filter on the allocation-group graph, tested differentially against the gate | M9 | — |
| M11 | Optional: background span release, incremental, domain transfer | M10 | — |

### 12.1 Triggers and progress (M9)

```text
pressure:  work ≥ work_threshold
           work = bytes allocated in D / c + number of nonzero decrements after the gate
progress:  pending_since ≠ NONE && safepoints − pending_since ≥ K   → enter active drain
active:    in active drain mode, a collection at EVERY following safepoint, until has_pending() == false
forced:    force_collect()
```

- **What counts as a decrement is not a promise about the source program (#526).** The compiler may leave out a lease it can prove redundant: taken and released again within one assignment,
  with no safepoint in between. Its E1 event and its part of `work` go with it. Two things must hold: **coverage**, every arena that lost a lease it had before the assignment is still reported; and
  **progress**, an assignment that started a generation still starts one. The second does not follow from the first. Then the pressure trigger may fire later, and nothing else changes. With
  `work_threshold = 0` every generation is taken at the next safepoint, whatever `K` is, so the same garbage goes at the same safepoints. (Accepted for #526. The one place where the compiler does it is the converting store of a local, §5.5.)
- **Pending work MUST NOT be lost.** A collection takes the current generation, and after it finishes the pending state follows from `has_pending()` (including candidates generated during `destroy_set`), not from unconditional zeroing.
- **Progress guarantee P.** If the gate is active and the graph has stabilized (no further mutations creating or removing edges to the arenas under consideration), then arenas that were dead at the moment of stabilization are reclaimed after at most `K + c` safepoints, where `c` is the number of additional collections in active drain (`c = 0` for T and for R with batch = the whole buffer, per Theorem R).
- A certified (§9.6) or pruned (§9.7) no-op consumes a generation at the safepoint where the empty collection would have, so it moves no reclamation: P is unchanged.
- The guarantee does not cover objects that legitimately became reachable again in the meantime (§3.5), nor programs that terminate earlier. The domain's memory returns when it ends.
- A program executing infinitely many steps passes through infinitely many safepoints, because there is a safepoint on every backedge and at every return (§8.4).

**Implementation note (#394, M9: triggers and progress).** `RuntimeState.trigger` separates pressure work (`alloc_bytes / 4096 + decrements`, dynamic allocations charged via `with_payload_charged` after the gate in non-`Off` modes), policy-accepted generations (`gen_events`, `pending_since`, `gen_t0`), and scheduling state (`safepoints`, `active`). Configuration uses `BORK_ADAPTIVE_GC_K` (`>= 1`, strict decimal `u64`, default `1`), `BORK_ADAPTIVE_GC_WORK` (`>= 0`, strict decimal `u64`, default `0` preserving pending-driven M6/M7 scheduling with empty-domain pressure disabled), and `BORK_ADAPTIVE_GC_TIMING` (`0`/`1`). `Policy::on_gate_open`, `on_decrement_nonzero`, and `on_internalize` return whether the event was accepted so rejected outside-`D` decrements in R can contribute to pressure without creating a generation. When pressure fires before `K`, `take_work` + `take_generation` consume the full generation `G1`, so `G1`'s dead cohort is reclaimed immediately (Theorem R / Lemma Precision, `c = 0`); events emitted by `destroy_set` form a new generation `G2` stamped at the current `safepoints` (and drained immediately if `active` was turned on). See [docs/mir/adaptive-benchmark.md](../mir/adaptive-benchmark.md).

---

**M9a telemetry (#498).** The runtime reports cumulative analysis work per kind (`bork gc work:`) and, with timing on,
revisited arena sets and exact pause percentiles (`bork gc timing-work:`). None of it feeds a collection decision, and
work is counted only under `BORK_ARENA_STATS`, snapshot markers or timing.
Baseline and open items: `docs/mir/adaptive-benchmark.md`.

## 13. Benchmark matrix

Independent axes: **allocator** {Paged, SmallArena} × **policy** {gate inactive / no Ref, R-pure, R-hybrid, T}.

| Workload | Goal |
|---|---|
| `arena_baseline`, `ref_baseline` | no regression of paths without Ref |
| `ref_graph_1m` | fragmentation and metadata of today's dynamic arenas (Paged vs Small) |
| `adaptive_mixed` 0 / 1 / 5 / 10 / 50 / 100 % | cost proportional to Ref usage |
| `adaptive_chain`, `adaptive_fanout`, `adaptive_cycles`, `adaptive_scc` (large SCC) | graph shapes |
| `adaptive_churn`, churn without allocation | trigger pressure vs progress |
| `last_root_then_idle_loop` | progress without allocation (backedge safepoints) |
| `repeat_decrement_big_live_graph` | adversarial for R (O(k·N)) |
| `small_dead_cycle_in_big_graph`, `many_small_cycles` | R vs T |
| `weak_observation_heavy` | cost and variability of observations (§3.5) |
| `long_cascade` (10⁶) | worklist |
| `adaptive_large_group_retention` | retention of large construction groups (§4.3) |
| `survivors_1 / 1000 / 10000` (#108) | holder memory, retained pages, peak and steady state, live/dead proportions, repeated rounds |

**Metrics:**

- execution time, throughput;
- peak RSS, live/reserved bytes, metadata;
- latency of allocation and of reference updates;
- number and cost of collections (separately: analysis, `destroy_set`, payload reclaim);
- P50/P95/P99/max pauses;
- reclamation latency (in safepoints and in time);
- number of backward leases.

Implementation report, calibration grid, paired microbenchmarks, and matrix notes (full 5-run `accept` pending in #498): [docs/mir/adaptive-benchmark.md](../mir/adaptive-benchmark.md) (#394).

---

## 14. Mapping of issues #106–#125

**[NEEDS VERIFICATION]** The content of #106, #108, #118 and #122 is known from the reviewer's summary. The other issues are known only from their titles. The mapping is a proposal for the owner to check.

| Issue | Topic | New architecture | Proposed status |
|---|---|---|---|
| #106 | formal semantics | §3, §5. The requirements (independent holder, collection of rootless cycles, a plain ArenaRef does not adopt, `toRef`, expired targets, candidate not via target) are covered by §3.2–§3.5 | rewrite as RFC 0008 |
| #107 | relocatable identity | rejected (§15) | close as *superseded* |
| #108 | placement and bounded retention | eager placement + SmallArena (§4.2), survivors benchmarks (§13) | rewrite the scope |
| #113 | stable identity and ABI | identity = stable address. ABI: §6.3 | rewrite (ABI) |
| #114 | relocation metadata | rejected | *superseded* |
| #115 | reverse candidate registry | replaced by count-rooted roots and the candidate buffer (§9) | *superseded* |
| #116 | pinning, borrow barriers | unnecessary without relocation. Protection through SP (§8.4) | *superseded* / part of M5 |
| #117 | choice of the adopting owner | unnecessary (adoption is emergent from RC) | *superseded* |
| #118 | last-strong handoff | the same Live relation without a handoff (§3.2) | *superseded* |
| #119 | physical relocation | rejected | *superseded* |
| #120 | reference reclassification | `classify(.., adaptive)` and rehome (§5.2, §6.2) | rewrite |
| #121 | packing of survivors | replaced by SmallArena | *superseded* |
| #122 | SCC, cycles, multiple adopters | `Garbage(S)`, R and T (§8–§9). SCC only in proofs | rewrite |
| #123 | integration tests | §11.3 | rewrite |
| #124 | performance | §13 | rewrite |
| #125 | thread safety | isolated domains. No sharing in the MVP (§1.2) | rewrite, defer |
| #109–#112 | unknown | — | **to be verified** |

Changing the issues happens only after the owner accepts the RFC.

---

## 15. Rejected concepts

| Concept | Reason for rejection |
|---|---|
| Physical promotion Arena → Adaptive Heap | invalidates `object` in all aliases (a Weak after promotion sees `None`), requires closure over `Arena`/owned edges, a `Borrow` into a lexical ancestor cannot be reclassified, breaks `DropEntry.value` and `Vec` headers (the `arena` field), complicates equality, and leaves an inconsistent state on OOM during promotion. Violates the existing principle “placement before allocation” |
| `ObjectControl` / indirection / change of the `RefHandle` layout | with late conversion `ArenaRef → Ref` every `ArenaRef` target would have to be relocatable, so the fast path of a plain `ArenaRef` disappears |
| HoldHeap | duplicates existing mechanisms: an observation pin is a counted lease, and the `Draining` state blocks upgrade. Without relocation there is no “resolving” window |
| Reverse index of all references | roots follow from the counters (`external_S`), and edges from the trace |
| A separate object-level heap/GC | creates mixed arena–heap cycles invisible to both mechanisms |
| Pure tracing from registered roots | requires stack maps or scanning all lexical arenas (a global GC). Loses deterministic RC for acyclic garbage |
| Runtime SCC (Tarjan) | unnecessary for correctness. SCC is used only in proofs |
| Static `may_cycle` (SCC of types) in the MVP | the type graph ≠ the ownership graph (construction groups, colocation, hidden leases). A false `false` breaks completeness. Moved to M10 on the allocation-group graph |
| Certificate over a prefix of `ArenaId`s (#502, B0) | the prefix takes in whatever exists when it is issued. A request in flight becomes a member or one of its few roots, and its end voids the only certificate; older arenas with roots of their own keep it from being issued. Measured in `docs/mir/data/502/m0/` |
| Strict Weak semantics | downstream retention (an acyclic object held by a cycle), plus `Eq` and `strongCount` depending on the moment of collection. Full determinism would require a collection at observations |
| Collection inside `pop`/`reset` | arena lifetime boundaries are not automatically consistent safepoints |
| Replacing hidden leases with Weak without proof | risk of UAF of direct object handles |

---

## 16. Decisions awaiting the project owner

| # | Decision | Owner decision (2026-12-02) |
|---|---|---|
| D1 | Relaxed observation contract (§3.5) | yes |
| D2 | Public builtin `collect()` | not in the MVP. `force_collect()` only in the harness |
| D3 | Hidden backward leases (§7.3) | audit first, then decide. Goal: code without Ref has no collector |
| D4 | `ArenaRef → Ref` allowed under P1′/P3 | yes |
| D5 | Policies: R-pure and T are primary, R-hybrid optional. The default production policy after benchmarks | yes |
| D6 | `strongCount`/`weakCount` as diagnostics | yes |
| D7 | The default `Ref<T>` is adaptive; today's `Ref` is renamed to `ArenaRef<T>` (an explicit, non-adaptive handle). The first explicit choice of reference “strength” by the user, in contrast to `docs/references.md` (“no Weak<T>”) | yes (a language decision, see D10) |
| D8 | M2 and M8 as independent runtime projects before Ref. Gate Type System Project #8 only for M3+ | yes |
| D9 | RFC language: English (repository convention). Translated from the Polish draft in #380 | accepted |
| D10 | Renaming (#400): today's `Ref<T>` → `ArenaRef<T>`, `AdapRef<T>` → `Ref<T>`. The `ArenaRef` rename lands before M3 (#386), without a `Ref` alias. The corpus is then 100% `ArenaRef`; whether the gate of §7.2 stays off depends on the result of the D3 audit (§7.3), because `root_strong_if_dynamic` can create a Backward lease without `Ref`. Runtime names (`RefHandle`, `RefKind`) unchanged | decided by the owner |

## 17. Items requiring an audit before the *Accepted* status

| # | Audit | Method | Result (2026-12-02) |
|---|---|---|---|
| A1 | T1 and completeness of the `adaptive` flag at all reclassification sites and intrinsics | review of `mir/build`, `codegen/llvm`, the MIR verifier | **Result (#388):** DONE for the flag and ABI; adaptive executable lowering is public since #443/#450, and the `Capability::AdaptiveRef` gate was removed together with its enum variant. `RefOp::{Create, Store, Rehome}` carry `adaptive`; the verifier requires it to equal `is_adap_ref` of the slot and rejects a `Clone`/`MoveOut` between the two reference types (a planner-only cross-type `Clone` never reaches codegen). `adaptive` selects the classifier only, it does not imply a Backward result: a `Back` from a lexical owner is an external lease. Matrix below. |
| A2 | Impact of P3 on corpus placement | diff of `MemoryPlan` before and after on `programs/**` | **Result (#387, partial):** baseline 1347 rows (`tests/golden/memory_plan.txt`). One legacy `ArenaRef` change: `closure_field_ref_outer_block.bork` `Node` Dynamic LexicalScope -> Program (closure env in an outer object holds a captured `ArenaRef`; exit code and output unchanged). One new row: `check/adaptive_refs/conversions.bork` `Node` Program (P1'). `programs/build` has no `Ref<T>` sample, so adaptive plans exist for `check` samples only. **Interprocedural (#418), whole #420 against `main` (9b432a1):** `tests/golden/memory_plan.txt` goes 1348 -> 1402 rows: 54 new rows (all from new `programs/**` fixtures), 112 existing rows changed in 80 programs, none removed. The review-driven fixtures added after 348b26c only add rows and change no existing one. Callee summaries carry parameter may-aliases, lease owners and conditional hidden roots, and the planner fixed point tracks every monotone change; #418 stays open until review of #420 is closed. Adaptive executable lowering is public since #443/#450 |
| A3 | Double observation release (O1) in today's MIR | ledger + review of `ObservationRelease` paths | **Result:** DONE: in `mir/build/refs.rs` (`if val`) the slot is registered (`ObservationRegister`) and is not explicitly released. In `mir/build/own.rs:252` an explicit `ObservationRelease` concerns a slot without registration. No MIR path was found with a registration and an explicit release of the same slot. The runtime fix from §5.6 is still required (defense in depth) |
| A4 | TE+ (drop registry = exact trace) | ledger over the whole corpus | **Result:** verified for programs that reach teardown (#389): per-owner `(slot, target)` trace equals the exact ledger over the whole `programs/build/**` corpus (`ledger_mismatch=0 unmatched_release=0 live_mismatch=0 unowned_handles=0`; 414 programs audited). **Partial:** the 13 `*_aborts` programs end in SIGABRT before teardown, so TE+ is not checked on their abort paths (no checkpoint before an expected abort) |
| A5 | Safepoint emission satisfying SP | MIR verifier, tests with EAGER | **Status: static SP verification DONE (#390); runtime prerequisites DONE (#434 full executable gate, #436 Policy T, #437 destroy_set, #438 collector activation); language-level validation DONE (#443/#450): 39 public fixtures in `programs/build/adaptive_refs/` as of #481, the 234-unique-configuration matrix (+24 internal raw Buf/SegBuf configurations, `tests/adaptive_storage_calls.rs`, `docs/superpowers/plans/2026-12-17-481-evidence.md`: raw FreshIn/Forwarded/relocates/Rebound are proven by the internal fixtures and summary tests, not by the public container path) (`tests/adaptive_refs.rs`, report `docs/superpowers/plans/2026-12-17-481-matrix-report.md`), shape execution (`tests/adaptive_shapes.rs`), T1/O1 static and emission evidence (`tests/adaptive_mutations.rs`, `executable_gate`, `safepoint_gate`), and legacy strict equivalence over the 428 recorded paths. Remaining limits: Policy R/hybrid #392, SmallArena done (#393; A6 partial), triggers #394, no public collection API, `when` over `Ref` = `MatchRef`, no concurrent collection, no performance or universal verifier completeness claim. #440: the five executable-gate precision cases are implemented with paired controls, final independent acceptance pending, cases 3-5 without public CLI execution (`docs/superpowers/plans/2026-12-14-440-evidence.md`; alias class = terminal declaring class + field index, exact path only for bookkeeping, fail-closed per-callee effect summary, `oid` newest-instance must-fact); still conservative: per-callee effect summary with no per-argument precision, same terminal class/index fields always alias, no summaries for recursive/duplicate/unknown callees, enum/`Some`/array projections use the any-field-dead fallback, nested-place revival deferred.** Placement, the `SP:` findings of `lease::check_sp`, and the call-transfer, indexed-element and field-payload audits are specified in *A5 audit detail* below the table. |
| A6 | Metadata sizes | `size_of` tests, benchmark `ref_graph_1m` | **Result (#393, partial):** `hot_metadata_sizes` verified on 64-bit (`ArenaControl`=64 B, `BlockRef`=16 B, `SmallPayload`=80 B, `Payload`=112 B, `DropEntry`=32 B). `small_arena_churn` (1.01M arenas, 0.160s, 98.9% reuse, 1939→2193 pages) and `small_allocator_mixed_classes_scale_linearly_1m` (0.15s) pass. `tools/bench_ref_graph.sh` paired Paged/Small measured at 1k (RSS 7.5→3.4 MB, reserved 4.1 MB→74 KB) and 100k (0.36→0.24s, RSS 483→63 MB, reserved 412→5.6 MB); Small 1M measured at 3.01s / 514 MB RSS / 56 MB reserved (`docs/mir/ref-graph-benchmark.md`). **Pending:** paired Paged 1M run (skipped due to ~3.9 GiB available RAM < 6 GiB minimum). |
| A7 | Change of destruction order by the worklist | corpus + drop-order tests | **Result:** DEFERRED to #382 (worklist) |
| A8 | Hidden backward leases and scoped escapes | `BORK_LEASE_AUDIT` on the corpus | **Result:** DEFERRED to #385 (`BORK_LEASE_AUDIT`) |

### 17.A5 A5 audit detail (safepoint emission, #390)

**Status (#390/#434/#438): static verification DONE; see *M6a/M6d: what is enforced where* below. The historical detail that follows is retained for the placement/provenance rules; statements below that the poll is a stub or that codegen runs only `verify_safepoints` are superseded by #434/#438.** Emission: `StmtKind::CollectionSafepoint` at function entry (bodies with calls), after **each** `RegionExit`/`RegionReset`, on each loop latch and before `return`. `mir::safepoint::placement` re-derives it from the CFG, not the builder: a poll immediately before **every DFS retreating edge** (so every loop backedge, `continue` and nested loop; a poll elsewhere on the cycle does not count), directly after each exit/reset, and before each `Return`. `lease::check_sp` runs at every safepoint and every call (a callee may poll before returning) and rejects: an open T1 window; an observation released on some paths and still pinned on others (O1); an object whose slots are not all written (`building`, keyed by **allocation site**: the unwritten slots of each `Alloc` (class fields, enum payload including the nullable `Some` payload, array elements), completed **only by stores** through a name that stands for exactly that allocation; a read, an alias or passing it to a callee proves nothing, every alias shares the state, a site allocated again while its earlier object was unfinished stays unfinished (`stale`), and an unfinished object stored into another object or captured stays visible after its local is dead (`esc`). An unpublished incomplete object that no live local names is excluded: nothing reaches it and its drop is registered only after construction); a pointer used afterwards that has no proven protection path. Provenance is tracked per pointer local and per path (`Pv`): every way it got its value must be protected by a still-held observation pin (naming its slot: a new `Observe` into the slot revokes the pin of every earlier payload) **or** by every dynamic arena it may live in having a strong root whose **whole owner chain** was proven protected when the pointer was derived (a chain of dynamic owners is followed to a lexical/root owner, a cycle protects nothing, and the proof is dropped when that end owner's region ends or the arena is created again, so a later root never protects an earlier instance); lexical, caller and static storage is never collected. A `Ref` handle is **never** evidence: its static type does not say whether it is Strong, Back or Weak, so only the target arena of the observed payload counts (an `ArenaRef` points where its holder lives). A registration whose arena the T1/Conf rules reject is not trusted by SP (codegen does not enforce those rules). Provenance that cannot be derived (an unassigned local, an unknown arena, a `Ref` input where a pointer is expected) is a finding, never "safe". A call also requires every dynamic arena it is handed to be protected. Arena *identity* and arena *protection* are separate: an operand with no unique identity (`Ident::Unknown`, e.g. an object joined from two arenas) is accepted only when every arena its `pv` alternatives name has a protected strong root in its current instance (`arena_alts`); an alternative with unknown provenance, an unrooted arena or an earlier instance rejects it. Weak handles require no target protection. **The codegen gate runs `mir::safepoint::verify_executable_with`** (structure, Conf/T1/L0/I1/O1 findings and SP) since #434; the older SP-only gate is obsolete. Audit of the additional obligations of 8.4: *T1 window* and *O1 transient* (MIR-visible) are `SP:` findings above; *object under construction* likewise; `in_destruction == false` and *no active `borrow_mut` of `RuntimeState`* are runtime states that exist only inside runtime functions, and the only code that reaches `bork_gc_poll` is the `CollectionSafepoint` lowering (`lower.rs`), which runs between MIR statements, so they hold at every poll while collection is not run from `bork_arena_pop`/`bork_arena_reset`/drop glue (it is not). **Dynamic validation under EAGER is done at runtime level in #438 (level-B differential + generated-safepoint harness); language-level validation with executable adaptive `Ref` remains in #443. Known precision limit (not a soundness gap), see

**Field and buffer payloads**): field/element pointers are protected through their holder only, with no per-field edge tracking, so reads the rule cannot prove are rejected; and a `Buf` grow's bitwise copy is judged by the T1 rule, which codegen does not enforce (not an SP obligation: no poll falls inside the copy, see *Bitwise buffer copies*).

**Payload coverage audit (static, #390).** Every MIR operation that produces or transfers a direct payload pointer, and why the result is protected or rejected: *allocations* (`Alloc`, strings, arrays, enum slots) live in the resolved arena, protected by its root chain or because it is lexical/root/caller storage; *copies, moves, borrows, promotions* inherit the alternatives of their source (including `Old`), never the root state of the current instance of the arena; *field and payload reads* inherit the holder's proof only while they stay in the holder's own arena (`contained`: at most one class field, then enum payloads, or a final `String` element of a fixed-size array **local**, never one reached through a class field), so a second class field or any other element is **unproven**; *observations* are protected by the pin of the slot (revoked by a new `Observe` into it) **or** by the target arena, and a registration in a dynamic arena is only as good as that arena's own protection; *`Ref` handles* are never evidence; *closure environments* are judged by the arena they live in **and** by every pointer they captured; *call results* inherit protection only from the arena instances and payloads their lifetime depends on, decided by one **result-origin contract** (`RetOrigin`, `Derivation` in `lease.rs`). **Evidence:** an empty `ret_borrows` proves nothing (the builder writes it for every ordinary call, and a callee may return an owned argument: `return move param`). The origin comes from the allocation planner (`derive_memory_plan`, reusing its provenance flow of `promote_unknown`): a callee's result is `Fresh` only when its return value is *resolved* (no return path can forward, hold or read an argument, a call result or a place the analysis cannot follow) **and** nothing the returned value reaches (`State::reach`: nested objects, fields, stored references, helper stores replayed from callee facts) is a parameter's origin, so an object that retains an argument (`Holder(move p)`, or `fill(&rw h, move p)` through a helper) is `Unknown` even though it is freshly allocated, the body name is unique (generic instances are separate bodies), and the result is neither a managed reference nor a closure. A forwarded parameter, a conditional mix of fresh and forwarded paths, a recursive or nested call result, an unresolved callee and anything else is `Unknown`. The builder copies the planner's verdict into `TermKind::Call::ret_origin` (neutral builds, `CallClosure` and hand-built MIR are always `Unknown`). **Trust boundary:** the verifier does not re-derive the planner's analysis; `ret_origin` is trusted for MIR the builder produced (`mir::build` after `derive_memory_plan`), the same way the structural `ArenaRef` rule and T1 are inherited (see the M6 prerequisites); a hand-built body that claims `Fresh` is outside the contract. **Categories** (`Derivation`): `CallFresh` is protected by the arenas the call was handed alone (an argument's pin, root state or unknown provenance neither protects nor poisons it, and a call result never inherits an observation pin: a pin protects the observed payload, and the model has no proof that it protects *other* payloads of the same arena instance, so a result in the observed arena needs its own root); `CallDependent` (`Unknown`, `ret_borrows`, container methods, `CallClosure`, closure results) keeps every argument's provenance and the known owner of `st.f` never overrides it; a returned `Ref`/`ArenaRef` does not go through `derive` at all: its `pv` comes only from its tracked target (`st.refs` via `target_pairs`: `Arg(i)` is the argument's target, `FreshFree`, `RefArg`, `AnyScoped` and a missing summary are unproven), and a hidden result sink or `FreshFree` is never evidence (#473); `Alias` and `Capture` are statements, not calls. **Owner facts:** `st.f` records the arena a call was told to allocate in; the lifetime checks (carriers, Conf targets) use it as such. As a *payload owner* it is read only through `owner_fact`, which returns it only while the object's own provenance `pv` does not contradict it (a dynamic arena other than `st.f`, or any dynamic arena when `st.f` is not dynamic): a forwarded object handle lives where its argument does, so after `_13 = g(move _12)` with a result sink `_7` the owner of `_13` is unknown and every copy, move, borrow, projection, `ObjectArena`/`Home` operand of `_13` reads `pv` (`a_forwarded_class_result_keeps_the_protection_of_the_arena_it_really_lives_in`, which failed before: a *copy* of the forwarded result was accepted after the argument's arena lost its root). `owner_fact` also returns `None` when the object's provenance is unproven (`pairs: None`): a result sink is no proof of the owner of an object whose origin is unknown, and `resolve` (allocation through `ObjectArena`) uses the same accessor; an `Unknown` identity with provable `pv` alternatives (statement operands, like call operands) keeps those alternatives (`a_root_registered_through_a_result_of_unknown_provenance_is_no_protection`, `a_forwarded_class_result_is_judged_by_its_payload_whatever_sink_or_instance`). **Same-arena observation (documented precision limit, sound):** a held pin protects the observed payload only; a call result in the same arena instance needs its own root (`a_pin_on_the_result_arena_protects_the_observed_payload_but_not_a_call_result_in_the_same_arena`); arena-wide observation protection is not modelled. **Carriers:** an operand that is not exactly identified adds an unknown carrier arena to a returned `Ref` but never erases the known lexical carriers (`outlives` still sees them). Call results are derived from one **pre-call state**: every operand (hidden arena identities, the result's owner facts `st.f`/`carrier`, argument reach, the destination's own `pv`/`ref_old`) is read before the call result invalidates its destination (`hidden_own`, `hidden_alts`, `prev`; no operand is resolved a second time from the modified state). The result has a unique owner only when **every** hidden operand is exactly identified (`exact`); otherwise all alternatives are kept (`Input::Alts`), and an operand without provable alternatives makes the result unproven. They are judged by the arenas the call was handed (each dynamic one must be protected at the call; an arena `ident` cannot name uniquely (`Ident::Unknown`) is **not** itself a finding: it is accepted only when `arena_alts` proves every arena its alternatives name rooted in the current instance, and rejected when any alternative has unknown provenance, no strong root, or is an earlier instance) (a `Ref`/`ArenaRef` result is the exception: it is judged only by its tracked target from the callee summary, `Arg(i)` reading the argument's target from the state *before* the result overwrites its destination (`_r = f(move _r)`); the hidden arenas the call was handed say where the *handle* was materialised and prove nothing about the target, so `FreshFree` and a missing summary are unproven, #473). This holds for ordinary calls with empty `ret_borrows` too: a callee may return a reference to an argument's target or payload; *intrinsics* by the arena operand or the buffer they read. Assumption inherited from the planner (not re-checked in MIR): a `Fresh` result is materialised in an arena the call was handed (the result sink or caller parent) and a callee the planner cannot prove `Fresh` may return an argument; this is exactly what `ret_origin` records. A returned *reference handle* has no such guarantee. A field `ArenaRef` is structural (same arena as its holder or an ancestor); an adaptive `Ref` read from a field may be a Weak/Back handle to another arena and needs its own tracked target, else it is unproven. Conservative precision limits (sound): per-element/per-field targets are not tracked, so an object that holds any handle is unproven as a call argument. Lexical arenas are never collected, so a pointer into one is not an SP concern (use-after-region-end is the borrow/outlives checks' job and does not depend on a collector).

**MAY/MUST audit:** `registered`, `pending`, `cleanup`, `building`, `stale`, `esc`, `maybe` are may-facts used only to *report* protocol violations; protection comes only from must-style facts: `obs` (all states must hold), `rooted` (equal on every path where the arena exists, kept per pointer as `Root`), and the per-pointer alternatives `Pv` (capped at 8 alternatives, collapsing to unproven).

**Known precision limits (sound, tracked):** a store through a name that may be untracked storage never completes a slot (`UNTRACKED`), so a conditional re-initialisation through a merged name is rejected (#431); per-field edge tracking is not done, so a pointer read from a field is protected through its holder only.

**Which arena an operand names (#390).** `Home(l)` and `ObjectArena(l)` are not the region `l` was declared in: lowering reads the arena from the `{arena, object}` handle in `l` at run time (`arena_target_ptr`), except for `Ref`, text and array locals, which carry no arena and use the region they were declared in (`ref_homes`). `Ctx::ident` follows lowering: homed locals are `Cur(region)`; an object is `Cur(arena)` only when every way it got its value names exactly that one dynamic arena (`pv`), `Old(arena)` when one of them is an earlier instance, and `Unknown` otherwise (an `Unknown` operand is then judged per alternative, above). Every consumer takes the identity from there: a call's hidden arenas (`Old` is rejected), `RegisterStrongRoot` owners (`owner_leaf`: the end owner of a proven chain, also through an earlier instance whose own root still holds), `ObservationRegister` (`Old`/`Unknown` go to `stale_reg`), `RefOp::Create` targets (`ref_old`, or unknown), and `derive` for allocations and copies (an `Old`/`Unknown` arena operand overrides `st.f`). `Root::Old(leaves)` remembers what rooted an earlier instance before it was replaced; that is used only to prove the chain of an arena the instance owns, never as protection of a payload, a reference or an observation in it.

**Reference targets (#390).** A reference held in a local is judged by that local's own tracked target (`pv`, set at `Create`, `Clone`, `MoveOut`, `Store`, `Rehome`, copies and constants), never by where the local is declared; a reference read from a field is, by the structural rule above (same arena or an ancestor), protected exactly when its holder is, in the same instance.

**Arena instance identity (#390).** A fact that names a dynamic arena `_n` means its *current* instance. When `ArenaCreateDynamic` writes `_n` again, evidence about the earlier instance is moved to finite shadows instead of being re-read through the new instance's roots: a pointer into it becomes `Root::Old` (copies keep it), the `Ref`s that may target it are listed in `ref_old` (propagated through clone, move, store, rehome and copy, joined by union), the observation slots registered in it are listed in `stale_reg` (never cleared by the new instance), the root edges it owned are dropped, and a root registered later protects only what the current instance holds. A slot's release registration is evidence only while **every** arena it was ever registered in (`cleanup`, which survives `ObservationRelease` and slot reuse) is itself protected in its current instance, because that arena's registry consumes whatever the slot holds when it is destroyed. No generation counters: one shadow bit per (fact, arena local).

**Dependencies on T1/O1/L0/Conf (audit).** *T1 window:* an SP finding itself. *Bitwise buffer copies:* `BufGrow`/`SegGrow` are single MIR intrinsics and polls sit only between MIR statements, so no poll falls inside the copy-then-zero window; any other bitwise copy of a counted handle is the open T1 window above. *O1:* SP reads an observation as protecting only while every path holds it pinned or registered, so a double release, a never-taken slot or a slot reused under a live registration simply protects nothing; the O1 findings stay in the executable verifier (not required by SP). *Conf / Scope(parent):* a registration or root the Conf rules reject is still applied by SP (so it can only add obligations, via its arena), never trusted as extra protection; an owner SP cannot name (`Foreign`, `AnyScoped`) ends no chain. *L0:* SP does not rely on lease-ledger consistency. *Runtime states* (`in_destruction`, active `RuntimeState` borrow): exist only inside runtime functions; `bork_gc_poll` is reached only from the `CollectionSafepoint` lowering, and neither `bork_arena_pop`, `bork_arena_reset` nor drop glue polls. *Structural validity* is enforced by `verify_executable_with` at executable lowering (#434); a hand-built body that is structurally invalid is rejected there and never reaches LLVM.

**Prerequisites for M6 — now satisfied (historical text, superseded):** (1) `Root::By` leaves treated as the verifier does (Policy T trace, #436); (2) observation registrations released only through the registry (#430/#438); (3) no run while runtime-only state is set (poll preconditions, #438); (4) dynamic validation under EAGER at runtime level (#438 level-B + generated-safepoint harness; language level in #443); (5) Conf/T1/SP established by `verify_executable_with` at lowering (#434). The collector is enabled by `BORK_ADAPTIVE_GC=tracing` (#438); the former stub/SP-only statements are obsolete.

**Field and buffer payloads (#390).** A payload read through a holder inherits the holder's proof only when the read stays in the holder's own arena (`contained`): one class field, then enum payloads, or a final `String` element of a fixed-size array *local* (the same rule as *Indexed elements*; `n.xs[0]` through a class field is rejected). That relies on three builder invariants: a `String`/nullable/array/`Vec` stored in a field is materialised into the holder's arena; an `ArenaRef` field targets the holder's arena or an ancestor (Conf at the store, which the executable gate verifies (#434), so SP trusts it for builder output only); a class-typed field takes an *owned* value (the frontend rejects a borrowed `&Box`), built in the holder's sink or living in a lexical arena. Everything else is unproven and rejected: a second class field, an element of a non-`String` array, any slot read from a buffer (`SlotLoad`/`SlotTake` give an unknown carrier). `payload_reads_through_a_dynamic_holder_are_accepted_only_inside_the_holders_arena` pins both sides. I found no accepted program that exposes an unprotected payload through a protected holder; this is an argument plus source-level probes, not a mechanised proof, and a hand-built body that violates the invariants is outside the contract. M6 must keep them true. The `T1:` findings of `BufGrow`/`SegGrow`/`SlotStore` (buffer not owned by the destination arena) are not `SP:` findings, so the codegen gate does not enforce them; no poll falls inside the copy, so they are not an SP obligation, but M6 must not rely on them being enforced.

**Indexed elements (#390).** `materialize` copies a `String`, a nullable, an array and a `Vec` into the destination arena but passes a class handle through with the arena it already has, so only the *element type* decides: a `String` element, read last from a fixed-size array *local*, lives in the array's arena and inherits its protection; a class handle, a nullable, a nested array, an element of another container, or of an array reached through a field keeps the provenance it was stored with, which is not tracked per element, so it is unproven and rejected when used across a poll (`container_elements_may_cross_a_later_call` pins the valid shapes: array, mutated array, borrowed array, `Vec::get`; `a_class_handle_in_a_lexical_array_…` and `nested_arrays_cannot_launder_…` pin the rejected ones). A class cannot be an array element in source today (`is_array_elem_supported`), so those two rejections are MIR-level guards for a future language change. **Assumptions SP inherits from the front end (not re-checked in MIR, pinned by source-level tests):** (1) `array_lit` *materialises* a `String` element (`copy_into` the array's arena), so it needs no outliving guarantee; `assign_index` stores the descriptor directly, so its source bytes must outlive the destination array: the ownership check rejects a value whose bytes live in a region inner to the destination's declaration or behind an observation (`a_string_element_is_only_stored_from_storage_that_outlives_the_array`, which declares the source in an outer region and the destination in an inner one, and an `array_lit` of an observed string used across a call). Nothing here extends to element types other than `String`; (2) an owned call result is materialised in the arena the call was given, a result that may alias an argument is judged by the argument (`ret_borrows`, container methods). A change to either rule invalidates the corresponding SP proof and must come with a matching SP change. |

**M6a: what is enforced where (#391).** *Trace enumeration:* one contract, `crates/bork_runtime/src/trace.rs::for_each_lease`, shared by the TE+ check (`debug-runtime`) and the collector; it reports every counted `Strong`/`Back` slot and every `StrongRoot` once (multiplicity kept, no dedup) and nothing for `Weak`/`Arena`/`Borrow`/observations. `DropEntry` carries `kind`/`trace` in every build (32 bytes instead of 16 per entry). *Codegen gate (#434):* codegen runs `verify_executable_with` on every body: the structural rules, the lease pass's findings (`Conf:`, `T1:`, `L0:`, `I1:`, `O1:` and the rest of its report) and SP. Of these, `Conf`/`T1`/`L0`/`I1`/`I5'` are also asserted by the runtime (`judge_lease`, `check_confined`) except for `ScopedTemporary`/`ScopedObservation` owners, which the runtime cannot see and which stay static obligations; `O1` is asserted only statically and by the debug ledger. *Trusted boundary:* `RetOrigin::Fresh` is derived by the planner (`mir/plan.rs`) and copied by the builder; no verifier re-derives it, so the collector trusts the planner's result-origin analysis exactly as the lease pass does. *#426 (classified in #434):* (1) calls: a `Buf` call result gets an owner only through the contract below; every other call result is still unknown, which only rejects. (2) same-owner `Clone`: the lease pass charges a clone as a counted lease of the lexical arena of its destination (`lease.rs`, `RefOp::Clone`: `conf(.., Some(eff(region)), .., classified = false)`), so the `Weak`/`Arena` exemptions that a classification made for the source's owner are never granted to the clone (`clone_same_owner` keeps the source's `RefKind` and does not reclassify); the verifier (`verify.rs`, `check_t1`) separately requires the clone to have the source's reference type, target included. The check does not compare the two owners and does not need to: whatever the source's owner was, the clone must satisfy `Conf` as a counted lease of its own owner, and its lifetime obligation (`outlives_holder`) as an uncounted one. Every `Clone` the builder emits writes into a fresh temporary or a binding of the current region (`build/refs.rs`, `place.rs`, `own.rs`, `expr.rs` closure captures); none targets another arena's owner. Pinned by `mir::tests::a_clone_is_a_counted_lease_of_its_lexical_owner_whatever_the_source_was` and the `same-owner clone` tests. What stays deferred is only the precision of the logical-owner comparison used by the ledger (#385), not a soundness condition of the gate. (3) cross-owner transfer stays rejected statically. (4) loops: a repeated site only loses facts (`multi`, `repeated`), never gains acceptance. (5) end-to-end evidence is the corpus under `verify_executable_with` plus `tests/executable_gate.rs`. Items (2)-(4) are deferred as precision work under #426.

**Buffer results (#434).** A callee's returned `Buf` gets a summary computed by the same verifier from the callee's body, never from the planner's `RetOrigin`: `Owned(k)` when, on every `Return`, the buffer is a new allocation of the body (`Site`), unpublished, unconsumed, with a single identity, owned by the arena of argument `k`, and the body hands no buffer to a call, closure or container copy. Everything else, including a callee that returns another call's buffer or has a name shared by two bodies, is unknown. At a call, `Owned(k)` gives the result the owner of argument `k` (`owner_fact`, so the pointer facts must agree), a new storage identity per call and no publication; the hidden `+current` arguments are where the callee was told to allocate for its result, never the owner of a buffer. Arena re-creation drops the owner of buffer locals named after the earlier instance.

**Class-field owners (#434).** `oid` names the allocation site of the object a local or `Ref` stands for, proven only through `Create` from an object of a single known site, `Clone`, `Rehome`, a bare copy and a successful `Observe`; `fo[(site, field)]` is the owner of the class value last stored there, set only for a holder of single known site and a value with a proven owner. Lifecycle: `fo` is dropped by calls, region exit and reset, `CopyInto`/`Promote`, re-creation of the owning arena, any write that may reach the field (restricted to the holder's class when the holder is not known) and a repeated allocation of the site; `fv[x]` (the owner `fo` gave a value read into `x`) is dropped when `x` is redefined (an observation slot or object local taken again), when the arena it names is created again, and when the region that owns it ends. A read `x = h.f` sets `fv[x]`, which only `Conf` consults (`resolve_owner`) and which passes the same provenance check as `f`; it never enters `pv` or `derive`, so it is not SP protection. Two objects of one class in one arena share nothing: the key is the site, never the arena.

**Storage identity and arena instances (#434).** Buffer facts have one representation (`mir/lease/storage.rs`, defined and tested there): a buffer local names a non-empty set of possible storages and may be consumed. A storage is `Known(k)` (the newest instance of the allocation `k`, or a field once a buffer was published into it), `Earlier(s)` (an older instance of the site `s` whose key a newer allocation took), `Empty(s)` (`bufEmpty`, no storage) `Entry` (the storage a buffer parameter named at entry: it predates every allocation of the body, so it may be another parameter's, an unrecorded or a field's storage and is never a `Known(Site)` or an `Earlier`) or `Unrecorded` (no recorded identity). A local with no entry is `{Unrecorded}`, so a path that never assigned it contributes `Unrecorded` at a join and missing information never becomes evidence. The join is the union of alternatives and the `or` of consumption; the lattice is finite (keys come from statements), so no widening is needed. *Alias rule:* an `Empty` aliases only itself; two `Known(Site)` or two `Earlier` alias only for the same site; a `Known(Site)` never aliases an `Earlier`; a field aliases a field of the same index; `Unrecorded` may alias every storage and another `Unrecorded`, unless the owners of the two names are `provably_disjoint`, which holds only for arenas created in the body against each other and against arenas of the caller (two `Param`s, a `Param` and `Sink`/`CallerParent`/`Root`, and `AnyScoped` are never disjoint). *Transitions:* an allocation (intrinsic or owned call result, one code path) makes the new name `{Known(k)}`, live, unpublished and born, and gives every other name of the key `Earlier(k)` (keeping its own valid storage and any consumption); a copy copies the fact (a consumed source gives a consumed copy); a load from a field is `{Known(Field)}`, from anything else `{Unrecorded}`; publication needs every alternative to be a born, unpublished, live `Known(Site)` and renames all of them to the field; a relocation (`BufGrow`/`SegGrow`) consumes every storage its pre-statement source may name and every other buffer local that may alias one (the statement's own results excluded), and the result is a new allocation; a source that may be `Unrecorded` may be any field's storage, so it also consumes every field key until the end of the body (`any_field_dead`; a later store into exactly `x.f` makes that field live again, and says nothing about `y.f` or another index; a relocation clears these stores, and a join keeps a field live only when it is live on both paths). The invariant this relies on is that a buffer is written only into a class field (`field_store` refuses every other destination for a non-empty buffer), so a consumed storage is reached again only through a name or a field load; `storage_model.rs` checks the abstraction against a concrete execution over real storage identities. A buffer relocated by a grow is rejected wherever it is used, including as an argument of a call. A summary and a publication accept only exactly that shape; `Unrecorded`, `Earlier`, `Empty` and any extra alternative are refused. T1 owner comparisons use the *current* instance of an arena (`Ident::Cur`): the destination of `BufGrow`/`SegGrow`/`SlotStore`, the holder of a field store and the argument arena of a call summary; re-creating an arena drops the owner of buffer locals and of cached `arenaOf` values (every `f` entry no pointer fact versions), while objects keep it because `ident` reads their instance from `pv`.


### 17.0 A1 matrix: reclassification sites (#388)

Flag source is always `tcx.is_adap_ref(<type of the slot written>)`. Runtime symbols: ordinary `bork_ref_{create_out,store_take_ptr,rehome_out}`, adaptive `bork_ref_{create_adaptive_out,store_take_adaptive_ptr,rehome_adaptive_out}`. Adaptive executable lowering is public since #443/#450 (the `Capability::AdaptiveRef` gate and variant were removed); the lowering tests go through `build_program` and the public CLI. Historical note: before #450 the lowering tests fed planner-mode MIR (`build_program_for_planner`) straight to `emit_module_from`.

`adaptive_flag_reaches_every_lowering_site` takes a corpus program, swaps `ArenaRef<` for `Ref<`, and checks **per emitted function** (glue functions included) that no ordinary classifying symbol is called and that the call counts equal the `ArenaRef` twin's. The `site` column is the function the site emits into; it must contain an adaptive call.

| Site | Op | Slot type for the flag | Builder test | LLVM test (function holding the call) |
|---|---|---|---|---|
| `mir/build/refs.rs` `ref_create` | `Create` | `e.ty` | `builder_sets_adaptive_on_create_store_and_rehome_by_slot_type` | `adaptive_flag_selects_runtime_symbols_through_lowering` |
| `mir/build/own.rs` `store_owned` (fields, enum payloads) | `Store` | field `ty` | same | same; `bork.mkEnum` (`return_object_with_ref_field.bork`) |
| `mir/build/stmt.rs` assignment to a `Ref` local | `Store` | the local's type | same | per-function check above |
| `mir/build/place.rs` `ref_element_store` (array element) | `Store` | `el.ty` | `array_element_stores_carry_the_flag_of_the_element_type` | `main` (`ref_array_out_of_block.bork`) |
| `mir/build/place.rs` `materialize` (result sink) | `Rehome` | `ty` | `rehome_into_the_result_sink_carries_the_flag_of_the_returned_type` | `adaptive_flag_selects_runtime_symbols_through_lowering` (rehome) |
| `buf.rs` `buf_store_in` / `SlotStore` over `Buf` | store | `elem` | n/a | `bork.Vec.push<Ref<..>>` (`vec/ref_promote.bork`) |
| `buf.rs` / `SlotStore` over `SegBuf` | store | `elem` | n/a | `bork.SegVec.push<Ref<..>>` (`segvec/ref_promote.bork`) |
| `value_ops.rs` `copy_owned_element` (array/`Vec` copy) | store | `elem_ty` | n/a | `main` (`ref_array_out_of_block.bork`), `Vec.assignFrom` |
| `value_ops.rs` closure copy glue | store | `tys[k]` | n/a | `bork.closure.copy.main$closure0` (`move_ref_capture.bork`) |
| `lower.rs` closure environment build | store | capture type | n/a | `main` (`move_ref_capture.bork`) |
| `value_ops.rs` `copy_ref_enum_into` (enum `CopyInto`) | store | `field.ty` | n/a | `enum_copy_into_stores_handles_with_the_adaptive_symbol`: the `enum.copy.<n>` block of `bork.closure.copy.main$closure0` (an enum captured by a `move` closure) must call the adaptive store, the `ArenaRef` twin the ordinary one; forcing the flag to `false` fails it. `bork.mkEnum` only covers `store_owned` of a directly built enum |
| enum payload store (`store_owned`) | store | `field.ty` | same as fields | `bork.mkEnum` (`return_object_with_ref_field.bork`) |
| `SlotLoad`, `SlotTake` | clone / move out | element type kept | `slot_load_and_take_keep_the_reference_type_of_the_buffer_element`, `same_kind_different_target_is_rejected_for_clone_move_and_slot_ops` (verifier) | `codegen supported()` compares the element type id |
| `Clone`, `MoveOut`, `Drop`, `Eq`, `IsNone`, observation | none | not reclassifying; `Back` behaves as `Strong` | n/a | `bork_runtime` `adaptive_newer_dynamic_owner_gets_a_counted_back_and_ordinary_gets_weak` |

Limits of the LLVM evidence: for the sites whose function is `main`, the check cannot tell which statement of `main` emitted the call, only that the function's calls equal its twin's with every one adaptive. Debug info for `Ref<T>` is covered by `debug_info_describes_adaptive_refs`.

Verifier: `adaptive` must equal `is_adap_ref` of the slot, and a slot whose type cannot be resolved to a managed reference is an error. `Clone`/`MoveOut`/`SlotLoad`/`SlotTake` need both sides resolved and of the **same full type** (kind and target, compared as `TyId`), and `SlotStore` stores exactly the buffer's element type; only `Rehome` converts (`same_kind_different_target_is_rejected_for_clone_move_and_slot_ops`, with matching-type controls, for `ArenaRef` and `Ref`). Codegen's `supported` compares the same full types. Codegen's `supported` repeats the `Clone`/`MoveOut` check. `lease::conf` gives no `Weak`/newer-owner exemption to an adaptive `Create`, `Rehome`, `Store`, `SlotStore` or owned closure capture. Verifier, lease analysis and the codegen shape checks use `is_managed_ref`; the remaining `is_arena_ref` uses are in typeck and the type queries.

### 17.1 MIR verifier for §5.4, §5.5 and §5.6 (#412)

`src/mir/lease.rs` runs one forward fixpoint per body (`verify` calls it after the structural checks). It keeps three
kinds of fact and joins each the way its use needs:

- **Must-owner** (object handles, `arenaOf` values, buffers): a join keeps a fact only when both paths agree. Used where
  equality must be proven.
- **May-target** (what a `Ref` can point into, what a live temporary or an observation can target, whose kind a copy
  carries, what a closure captured): a join is the union, with two rules for a local that has a fact on one side only.
  For targets (`refs`) and carried kinds (`carrier`) the fact is dropped, and no fact is *unknown*: the other path may
  have set anything. For closure captures (`caps`) the fact is kept, because no entry there means "captured nothing"
  and the union with it is the entry itself. A local with no target or carrier fact, or a fact holding `AnyScoped`, is
  *unknown and possibly any `DynamicScoped` arena of the body*. Every consumer expands it to all of them. Unknown is
  never treated as safe; it can only produce a rejection. A buffer local whose storage identity differs between two
  paths keeps both identities as may-aliases (`may_buf`), so a later relocation of either reaches it.
- **Arena order** (`created`, `older`, `maybe`, `multi`): an order fact is used only for a site that has run at most once
  on every path. A site that may run again (loop back edge, region entered again) loses it, and a region that ends or is
  reset drops the order facts of the arenas that die with it.

Facts name stable arena identities (`Lex(region)`, `Dyn(creating local)`, `Root`, `Sink`, `CallerParent`, `Param`,
`Foreign`), never another local, and every definition of a local drops its facts first. `ArenaRef` is resolved as
lowering does (`arena_of`: nearest pushed region).

**Proven** (each rule has a named regression test in `src/mir/tests.rs`, `tests/mir_build.rs` or `src/mir/lease.rs`):

| Rule | What is checked |
|---|---|
| Conf (§5.4) | A counted lease into a `DynamicScoped` arena `B` has an owner in `Scope(parent(B))`: a region nested in the parent, or a scoped arena whose own parent is. `DynamicFree`, `root`, the sink, an outer or unrelated region and an unproven owner are rejected. Applies to `RegisterStrongRoot`, `Create`, `Rehome`, `Store`, `SlotStore`, an owned closure capture and the registration arena of an observation. |
| Counted vs classified | `RegisterStrongRoot` is counted whatever the creation order, so it gets no `Weak` exemption; L0 (not to itself) and I1 (older to newer) are checked for every target, free or scoped, separately from Conf. An ordinary `Create` with owner == target is an uncounted `RefKind::Arena` and is not an L0 violation. Only a lease made by an ordinary `Ref` operation (`Create`, `Rehome`, `Store`, `SlotStore`, closure capture) is `Weak`, hence uncounted, when its owner is the newer arena (§5.2), and only for a site that runs once. |
| Branch joins | A `Ref` merged from branches that point into different scoped arenas keeps both; a call, a return, a capture, a pending observation or a region exit then sees both. |
| Store | `Store` gives the destination slot the stored value's targets and the new owner; a later clone, rehome, observation or call still sees the scoped target. |
| Temporaries | A live temporary is rejected at `RegionExit` or `RegionReset` of `r` if one of its possible targets is a scoped arena whose parent is inside `r`, a lexical arena inside `r`, or if it carries the kind of an arena inside `r`. |
| Clone | **Protected local lease** (defined here, not yet traced by a ledger): a clone into a `Var` or `Val` is a counted lease whose logical owner is `LexicalOwner(arena current at the clone)`. Conf is checked with that owner against every scoped target. The lease is released only by a `RegisterDrop` of the slot in exactly that arena: registration in an inner arena releases it too early, in an outer one after the variable's region, twice would release it twice, none leaves it pending; each is rejected, as is a return with it pending. The arenas whose uncounted kind the copy carries must outlive the variable's region. A missing or failed carrier fact is unknown, also across joins (a fact known on one path only is unknown after the join), never an empty obligation. At runtime the copy increments the strong count for `Strong`/`Back`, only the weak count for `Weak`, and no count for `None`/`Arena`/`Borrow`; the verifier does not know the class and, where its conservative proof needs it, treats the clone **as if it were a counted lease**. This proves lifetime and a single release, not that the new lease equals the source's logical owner; the ledger (#385) is where that trace belongs. A clone into a temporary is checked by the live-temporary rule; moving that temporary into a variable creates the same obligation (see the next row) and is checked with the counted `Conf` of a clone against the targets **that came from a `Clone`** (a separate set carried by the temporary through every `Move`, joined by union, empty for a call result, so the unknown targets of another path do not become the clone's). |
| Cleanup obligation (#468) | The release a lease owes is the `pending` set, joined by union. It is created by a `Clone` into a `Var`/`Val`, by a `Move` of a live `Ref` temporary into one (a temporary that was itself moved from another live temporary is live again, so any number of hops), and by a `Call` or `CallClosure` result written straight into one. `RegisterDrop` in the arena that owns the slot clears it. A `Store`, an argument handed to a call and a `Return` consume the temporary and never reach a variable, so they are accepted. A `Store` *into* a local `Ref`/`ArenaRef` `Var`/`Val` additionally needs that slot to be registered on **every** path (`registered_all`, a must-fact joined by agreement; `registered` stays the may-fact the double-registration and overwrite checks need), because the store leaves a lease only that registration releases; fields, enum payloads and elements are released by the holder's drop glue and are not asked for one. Rejected: a registration in another arena, a second registration, a call result or a `Clone` written over a pending or a registered slot, a return or the end of the region with it open, and (SP) a call or safepoint while it is open. The owner of the call's result is not consulted: unknown owner and a possibly `None` result keep the obligation. |
| Observations | A reused observation local drops the flags of its previous observation. A pin is released, or registered in an arena that dies with the observation's region and is in `Scope(parent(target))`. Registration is cleanup only when that arena closes. A return with a `Pinned` or still `Registered` state is rejected. A path that never took the observation is `Unborn`. A switch on the `absent` flag splits the states only while the flag is not redefined. A second explicit release is rejected. A registration is tracked as a cleanup authority independent of the pin (a consuming `ObservationRelease` clears the pin, not the arena's callback): the slot is not observed again while an earlier registration in an arena that is still alive can consume it. |
| Buffers | `BufGrow`, `SegGrow` and `SlotStore` need the buffer's proven owner to equal their destination arena. `x.f = buf` needs `x`'s arena. `x.f = y.f`, a second class field in the path, a call result without the proof the operation needs (a `Forwarded` result is the argument's own storage and may be published once when the argument qualifies) and `CopyInto`/`Promote` of a value that holds a raw `Buf` (found by a visited-set walk of the field types) are rejected. After a grow the storage, every local that names it, and every copy are consumed; a join that loses the identity keeps the mark; a store into the field revives only the field. Two locals may name one object and no alias analysis is used, so a consumed field is consumed under every base local (`x.f` and `y.f`), and rebinding a base local does not revive it (a revival made by a store through the old object is dropped when the base is redefined). `SlotView`/`SlotViewRw` check their second operand. **Contracts of calls (#467).** A verified body exports `BufEffects`: the owner requirement per `(buffer argument, arena argument)` pair (`AllowEmpty` < `Strict`; a missing entry is no requirement, a missing summary is no knowledge), the buffer arguments it may relocate, and `FieldGrowth` (`NoGrowth` < `Rebound` < `Unknown`). A caller proves each requirement at the call, relocates what the callee may relocate, and treats `Rebound` as "old aliases of a field's storage are dead, a fresh load is fine" and `Unknown` as "every field's storage may be consumed"; contracts are read only from the settled states of the fixpoint. A grow of a body's own allocation is no growth through fields. Growing a buffer reached through one field (`this.buf`) consumes that field and its aliases; any other projection is rejected. A value is "holding a raw `Buf`" through class fields, enum payloads and nullables (the walk covers mono enums). |
| Event lemma | A `Ref` slot registered for drop, and a `Ref` field, are written only by `Store` (acquire, then release); a call result may not overwrite a registered slot. A constant (`None`) written into a field, and a `Store` with `fresh` (which zeroes the slot first, so would discard a lease without Release), are allowed only into a slot of an object allocated in this body that nothing has written and that has not been copied or passed on (a use of the handle ends its freshness; class fields, enum payloads and constant array indices are the slots covered). Variable and temporary writes (`x = None`) are owned by the value checker (`check_values`) and the borrow checker, which this pass does not repeat. The other owner changes are the `check_t1` shapes. `Store` needs no candidate-buffer notification here. |
| Leaving the body | A scoped `Ref` may be captured by a closure inside the body (an owned capture needs the Conf rule above, a non-owned one is a borrow of the body's own `Ref`). The closure value then may not leave it: neither it nor a `Ref` that may point into a scoped arena is a call argument or a return value. The captured targets travel with the closure, its copies, a field it is stored into (the holder carries them, and a read of a callable from the holder inherits them) and a closure captured by another closure. A projected `Ref` place (`obj.ref_field`) has unknown targets and is checked as possibly scoped. A closure returned by a call is treated as possibly capturing any scoped arena of the body: no interprocedural analysis proves that a callee given an object whose field holds a scoped `Ref` cannot capture it. |
| Codegen | `bufGrow` of `Ref` elements is `memcpy` then `memset` of the source, no call between; `segGrow` copies nothing; closure environments are re-homed by clone, store and register. |

**Conservative** (rejects programs it cannot prove; none is silently accepted):

- Facts do not cross a call, with two exceptions: buffer results (#434, #467: `FreshIn` and `Forwarded`) and the owner requirements and effects of a verified callee (#467, below). A call with no verified contract that may reach a buffer is assumed to relocate every buffer it is handed and every field's storage. A `Buf` argument has no owner and a call result has one only through a summary; it is rejected where an owner is needed. A
  reference read through a field or a buffer slot, or returned by a call, is unknown and so possibly scoped; for an adaptive
  `Ref` see "What an adaptive `Ref` may target" below.
- A path through a second class field (`x.a.b`) has no known arena.
- A `Ref` into a scoped arena may not leave the body at all (P3 is expected to keep such groups out of those flows).
- Order facts are dropped for any site in a loop, even where the order would hold.
- A class value read out of a field (`x = h.f`) lives where the value was stored, not where its holder lives (#470), so its
  provenance may differ from the holder's. The owner `fo` proved for the field (`fv`) is **not a proof of protection by itself**.
  A field fact is built only on an owner that the provenance of the stored value proves: for a dynamic arena `n`, every way of
  that provenance must name exactly `{n}`. Four cases stay apart:
  - *owner arena proven, instance current*: the read gives `x` the root state of `n` now; a pin the holder carries is inherited only
    by a way that names that same arena as its current instance;
  - *owner arena proven, instance earlier* (some way is `Root::Old`): a scope-only fact for Conf, `Root::Old(None)` for SP, no
    order exemption, no pin; a current root never protects it;
  - *owner arena proven, instance unknown*: not reachable (an exact provenance always says which instance); the verifier would
    treat it as the earlier case, never as current;
  - *owner arena not proven* (no provenance, an empty or unproven way, another arena) while the value claimed a dynamic arena: no
    field fact, so Conf has no owner for `x` and rejects the lease as not proven; and the field is marked (`fo_poison`), so a read
    of it is unproven for SP and never takes the holder's root or pin.
    `fo` is a must-fact (it needs one exactly identified object); `fo_poison` is a may-fact (union at joins). A write of such a
    value marks the field of every object its holder may be (`pts`, or an untracked key); a read is unproven when any object its
    holder may be is marked, whether or not the holder has an exact identity; a positive fact for one possible object does not hide
    the mark of another. A mark is cleared only by a proven store into an exactly identified object of a site that ran once; a weak
    update, a site that ran twice, a new allocation of the site, region ends and calls keep it (conservative: an earlier object of the
    site may still be named by a local). Footprint: a write of an unproven value marks what `fo_write` would invalidate: the one site
    of an exactly identified holder, else every site the holder may name, every site of the holder's class and the untracked objects of
    that class (a per-class key); a read checks the same keys. A value claims an arena by `st.f`, by naming a dynamic arena or an earlier
    instance in `pv` unless every way of the value and every way of the holder name the same single arena as a current instance (`pv`
    is a set of ways per local, not a relation between two locals, so equal unions of several arenas prove nothing; a holder with no
    known provenance is a claim too), or by the poison flag (`Alt::poison`) that a read of a marked field leaves in the value's
    provenance (so storing it into another field marks that field too). The flag is provenance, not protection and not ownership: a
    marked way proves nothing, never strengthens `pairs` or `obs`, survives `both`, `cap` and `derive`, leaves real pins as they were,
    and is cleared only by redefining the value; a marked value proves no owner even when `st.f` and its other ways say
    one (`owner_instance`); widening (`cap`) marks a result whose ways were marked or named a dynamic arena; a field's mark is cleared only
    by the proof above. A store `h.f = a.child` of a class value read straight from another field moves a proven owner (and its
    earlier-instance state) when both holders are exactly identified, and keeps the mark otherwise. A store of a value with
    missing `pv`, empty `Pv`, `pairs: None`, or `poison: true` marks the destination field (#489). Only static/lexical
    storage (`pairs: Some({})`, `!poison`) on every reachable way, or a single current dynamic arena provably equal to the
    holder's single current arena, is not a claim.
  Joins keep every way and never strengthen one. **Sound contained-read rule (#489).** Absence of `fo` and `fo_poison` is
  never evidence of containment. For every class-value field read `x = h.f`, the verifier applies the following strict
  precedence:
  1. Valid `fo` (the holder resolves to one exact site `site_of(h)`, `fo[(site, k)]` exists, and `(site, k)` is **not**
     poisoned): `field_read_pv` derives `x`'s provenance from the stored owner (and its `fo_old` instance state).
  2. Explicit field poison (`field_may_be_poisoned`: exact site, any `pts` site, or untracked/class-site footprint), or a
     non-closure call with `FieldEffects::Unknown` (`fo_poison_all`): `x` becomes `poisoned()` (unproven and marked, so a
     later store propagates the mark and never resurrects provenance).
  3. A `CallClosure` (or a callee with `FieldEffects::ClosureUnknown`, `fo_poison_closure`) when the field is **not** in
     `Summaries::contained_fields`: `x` becomes `poisoned()`.
  4. Independent whole-program containment proof (`Summaries::contained_fields`): `x` uses `derive` only within what the
     holder's own provenance guarantees (keeping `Old`, `Unrooted`, and `poison`).
  5. Otherwise: `x` becomes `unproven()` (unmarked unproven provenance; blocks inheritance of the holder's root/pin and
     marks any field it is subsequently stored into).
  `unproven()` and `poisoned()` stay distinct: an unknown read with no fact and no mark yields `unproven()`; an unproven
  write, explicit invalidation, or unknown call yields `poisoned()`. Neither automatically rejects the read itself; SP
  rejects only when a subsequent use requires a protection proof that the value lacks.

  **Interprocedural field effects (#489).** `Summaries` computes canonical per-callee `FieldEffects` over
  `FieldId { class: String, index: u32 }` (monomorphized class instance name and field index): `Known(BTreeSet<FieldId>) <
  ClosureUnknown < Unknown`. Absence of a summary is `Unknown`, never empty. Direct effects audit every `StmtKind`,
  `Rvalue`, `RefOp`, `IntrinsicOp`, and `TermKind` exhaustively (no wildcard): bare locals and typed single-step non-class
  slots (enum variant payloads, nullable payloads, array elements) produce no class-field effect; buffer intrinsics
  (`SlotStore`/`SlotTake`/`SlotDrop`/`BufGrow`/`SegGrow`) mutate raw buffer slots, not class-object fields (they remain
  `false` in `field_preserving`, which stays independent for buffer-revival invalidation); `Promote` into a non-bare place,
  nested class-field projections, `Rvalue::Closure`, and untyped projections yield `Unknown`; `CallClosure` yields
  `ClosureUnknown`. Transitive effects propagate monotonically callee-first; a complete recursive SCC of unique verified
  bodies converges to the union of its members' direct and external effects, while any incomplete call or `CallClosure`
  widens the SCC accordingly. On a call with `Known(fields)`, the caller invalidates `fo`/`fo_old` for every matching
  class/index (and marks `fo_poison` unless the field is proven in `contained_fields`), leaving unrelated fields and classes
  intact. On `ClosureUnknown` or `Unknown`, the caller clears `fo`/`fo_old` and sets `fo_poison_closure` or
  `fo_poison_all` respectively so fields with no prior `fo` entry also fail closed.

  **Whole-program containment proof (#489).** `Summaries::of` runs in three non-circular phases over deterministic
  callee-first SCCs:
  - *Phase A*: computes transitive `field_effects` once per SCC (syntactic + external effects only; recursive SCCs
    converge to the exact union when every external callee is known, or widen to `ClosureUnknown`/`Unknown`).
  - *Phase B*: runs a single callee-first `run_with_audit` pass with `contained_fields` empty (no `derive` fallback is
    ever used). Closures never defer buffer requirements (`defer = !is_rec && !is_closure`). Populates
    `effect_only.ret_in_sink` and `effect_only.field_preserving` only for verified (`found.is_empty()`) non-recursive
    bodies without unexportable deferred buffer requirements, records `had_unproven_field_read` per body, and collects
    settled `BlockAudit`s.
  - *Phase C (transactional export)*: builds final summaries in callee-first SCC order via `build_final_summaries`,
    recomputing recursive SCC `field_effects` against final `sums` (so if an external callee lost its summary, the SCC
    widens to `Unknown`) and re-verifying any non-exportable body with deferred requirements with `defer = false`. Reuses
    a Phase B result only when `found` is empty, `had_unproven_field_read` is false, and every callee has no exported
    `buf`/`ref_results`/`effects` summary and matches `field_preserving`, `ret_in_sink`, and `field_effects`. If **any**
    body fails verification (`!all_verified`) while `contained_fields` or `ret_in_sink` was non-empty, the entire Phase C
    result is discarded and rebuilt from scratch with both sets empty — guaranteeing that no exported summary ever depends
    on an invalidated premise, independently of SCC order. An unverified body removes both its `field_effects` and
    `field_preserving` entries.

  A field enters `contained_fields` only when every body in the program is unique and verified, every `Rvalue::Closure`
  names a unique verified body (`all_names_unique`), no body contains an unknown named call or an unclassified class-field
  write, any `CallClosure` occurs only when `closure_bodies` is non-empty (every possible closure target is therefore
  audited), the field has at least one audited write, and every write to the field proves one of:
  - `SameArena`: holder and value share the same exact current arena identity (`owner_fact` equal and `owner_instance ==
    Some(false)` for both — neither `Old`, `Unknown`, nor poisoned).
  - `IfCaller`: a `ResultSink`/`Param` relation verified across every call site in the program by `resolve_caller_cond`
    using an explicit heap stack (no compiler stack recursion), path-local cycle detection (`visiting`), and non-cycle
    memoization (`memo`, skipping cache insertion whenever `hit_cycle` is true so converging acyclic diamond call paths
    succeed while true cycles fail closed per I7). Closure bodies always return `false` for `IfCaller` and
    `all_callers_lexical`. At each call site, `IfCaller` accepts only:
    (i) equal resolved actual arena owners (`ho == vo`); (ii) `Own::Lex(rh)` and `Own::Lex(rv)` in the caller where
    `lex_encloses(caller, rh, rv)` proves `rv` is a lexical ancestor strictly enclosing `rh` (so `rv` is entered before
    and exits after `rh`, never the reverse); or (iii) `Own::Lex(_)` for the holder and a parameter `CallArena::Arg(_)`
    for the value where `all_callers_lexical` proves every acyclic call path supplies an `Own::Lex(_)` from an ancestor
    frame (which strictly outlives the callee's local lexical region). Mixed dynamic/lexical call sites and cycles fail
    closed.

    *Distinction between lexical nesting, instance lifetime, storage validity, and root/pin protection (`RegionReset`/`RegionExit`):*
    `mir::verify` (`src/mir/verify.rs:388`) enforces `st.regions.last() == Some(r)` for every `RegionReset { region: r }`,
    and `mir::build` (`src/mir/build/stmt.rs:220-232`) emits `RegionReset` only in a loop latch after `scope_exit`.
    Consequently: (a) an enclosing lexical region `rv` cannot be reset while an inner region `rh` is open, and a callee
    cannot reset a caller's ancestor lexical region; (b) resetting `r` destroys storage allocated in `r` (`Own::Lex(r)` is
    no longer reachable by any live local under the region/escape checker), while `fo_transfer` clears `fo`/`fo_old` and
    **preserves `fo_poison`** so a poisoned field never falls back to `contained_fields`/`derive`; (c) for dynamic holders
    (`Own::Dyn(n)`), `Ctx::close` (`src/mir/lease.rs:2748-2798`) removes `st.rooted`/`st.fv` entries dying with `r`,
    removes `ObsSt::Pinned` for observations born in `r`, calls `end_instance`, and downgrades every `Root::By(os)` /
    `Root::Old(Some(os))` whose owner satisfies `dies_with(o, r)` to `Root::Unrooted` / `Root::Old(None)`. A subsequent
    field read through global `contained_fields` -> `derive` therefore inherits only the holder's downgraded provenance
    (`Root::Unrooted` or `Root::Old(None)`) and SP rejects it at the next safepoint; it can inherit a current root only
    when the dynamic arena's root actually survived `r`.

  **`ClosureUnknown` contract (#489).** `CallClosure` yields `FieldEffects::ClosureUnknown` (strictly weaker than
  `Unknown`). On `ClosureUnknown`, local `fo`/`fo_old` are cleared and `fo_poison_closure` is set. A field read under
  `fo_poison_closure` may still use `contained_fields` only when the closed-program audit proved `all_names_unique`,
  every `Rvalue::Closure` target is in `audits`, no `CallClosure` appears with empty `closure_bodies`, every write inside
  every closure body is `SameArena` (e.g., allocating directly in `object_arena(x)`), and no closure body contains an
  unknown call or unclassified write. Any `IfCaller` or unproven write inside a closure body disqualifies the field.

  **`ret_in_sink` contract (#489).** `Summaries::ret_in_sink` records verified non-recursive `result_sink` bodies whose
  every reachable return yields a handle with proven `owner_fact == Own::Sink` and `owner_instance == Some(false)`
  (neither `Old` nor poisoned). It resolves only the caller-side `hidden.last()` sink owner; it says nothing about fields
  stored inside the returned object and is cleared transactionally if any body fails verification.

  **`CopyInto` header vs element provenance (#489).** `copy_vec_into` allocates a fresh `Vec`/`SegVec` header and buffer
  in `arena`, deep-copying/re-homing `Callable`, `Ref`/`ArenaRef`, and `String` elements while shallow-copying plain
  values (including class handles: `src/codegen/llvm/value_ops.rs:208-218`). Explicit `poison` propagates from either a
  bare or projected source; missing `fo` on a handle-free container (e.g. `Vec<i32>`/`SegVec<i32>`) does **not** poison
  the fresh copy (`value_copy` preserved). When the element type satisfies `tcx.holds_object(e)` (shallow-copied object
  handles), any unproven bare source or any projected source keeps `poison: true` on the copy so header ownership never
  erases element-handle provenance.

  **Remaining precision limits:** bodies verified in isolation (`Summaries::default()`), programs with external or
  unverified calls, duplicate names, cross-dynamic-arena writes, and unproven writes get empty `contained_fields` and fail
  closed; no generational arena identity exists; `#482` and Policy R remain out of scope.

**What an adaptive `Ref` may target (#530).** A `Ref<T>` read out of a field, an element or a call result has no tracked target. Taken for "any scoped arena
of the body" it was refused beside every scoped object, also one it can never point at. The type says more, but not by itself: a callee can turn an `ArenaRef`
it reached through an argument into a `Ref`, and the arena behind it may be a scoped one of its caller. So the type is used only under a condition the verifier establishes.

*Invariant.* Take one activation of a body and a point of it. **While `adap_open` is false there, no `Ref<T>` that exists, wherever it is stored, targets a
`DynamicScoped` arena this activation made.** Nothing else is claimed. The target may be unknown, a lexical arena, an arena of another activation, a free one of any age; the
invariant names no owner, no lifetime and no protection, and it is weaker than I5′ (which says `D_free`): the assertion of the runtime (§6.3) stays for the rest.

*Establishment.* Only two operations make a `Ref<T>` out of something else: an adaptive `Create`, and an adaptive `Rehome` of an `ArenaRef`. Their target is read from the
arena facts or from the tracked target of the `ArenaRef`, never from the type of the result:

| target | in this body | in its contract (`BufEffects::adapts`) |
|---|---|---|
| a scoped arena of this body | error `I5'`, and `adap_open` | |
| not proven (`AnyScoped`) | `adap_open`; no error | an arena it cannot name |
| the arena of a parameter object, the target of a parameter reference | | that argument |
| the result sink, the caller's parent arena | | an arena it cannot name |
| an arena of its own that is not scoped, a lexical one, the root, `Fresh`, `NotScoped` | | |

Two facts are not taken at their word. (1) The owner fact `f` of a call result names the arena the callee was told to allocate in, but the callee may have handed on an object of a caller. `placed` holds the objects that
are where `f` says: a parameter, an allocation of this body, a call result proven built by its callee (none yet: the planner's `RetOrigin::Fresh` is a claim and is not honoured, RFC 0009 §10), and a copy of one of them. A handle made from any other object, adaptive or not, counts as not proven. (2) The facts of a variable a closure
captured by address do not follow what a call of the closure writes (#533). If any closure of the program captures a reference or an object by address, every `CallClosure` counts as not proven.

*Boundaries.* A call may do what its callee's contract says: each argument in it is judged as a target of the caller, with the same table. A callee without a verified summary may
have adapted anything. The contract covers everything the callee calls; a recursive component is analysed as if none of its members adapted, and again without that premise if one does. A
`CallClosure` adapts nothing only if no closure body of the program does and none captures a reference or an object by address.

*Preservation.* Everything else copies a `Ref<T>` that exists. `verify.rs` (`check_flows`) compares the types at both ends of every flow: `Assign`, `Move`, `Borrow`, `CopyInto`, `Promote`, `Slice`,
`Store`, `SlotStore`, slot reads and views, buffer growth, `Observe`, `match` bindings, captures, the arguments and results of calls and closure calls, and a closure against the function it names. If they are not *compatible*, and either may hold a handle, that is an error. So a slot of type `Ref<T>` is filled only from a `Ref<T>` or by the two operations above.

*Compatible types.* The relation is the one the unifier of the type checker decides for types without variables, written a second time (`compatible`): the unifier wants inference variables and a type context it may change, and the verifier has neither. So that the two cannot drift apart, a test asks both about every pair of a set of types with every constructor in it. A difference between them is a bug, with two exceptions at the end.

- Two function types: the same kind (`Fn`, `FnMut`, `FnOnce`), number of parameters, parameters and result. A signature alone is not enough: calling an `FnMut` writes its environment.
- A closure and a function type: the kind of the function is at least as permissive as that of the closure, and the signatures are compatible.
- Two closures: the same expression, with compatible captures, parameters and result (one expression in two instances of its function). Two expressions of one signature are two types.
- Classes and enums: the same definition and compatible arguments. Arrays: also the same length. Borrows: also the same flag, `&T` is not `&rw T`. `ArenaRef<T>` and `Ref<T>` are compatible with their own kind only.
- Any other pair is not compatible, also one with a type parameter, a projection or a constructor added later.

All of it holds at every depth: `Cell<closure>` is compatible with `Cell<() -> i32>`. The relation is symmetric, because a value of the second type may be assigned to a variable of the first. It is **not an equality and not transitive**: two closures both fit the function type, and not each other. So
a value may reach a variable of another closure's type through a function type. No handle changes its type by that: the captures of a closure are read only by its own body and copied and dropped only by its own glue, and both are reached through the environment, never through the static type.

The exceptions: a type that already has a diagnostic is compatible with everything for the unifier, to report an error once, and only with itself here, because no MIR is built from it; and at the outermost level of a flow a borrow counts as the value it borrows, whatever its flag. In MIR a borrow of a handle is the handle, `Borrow` makes one of the other,
and the type checker has judged who may write through it. Inside a type (an argument, an element, a parameter, a result) the flag is part of the type.

*Narrowing.* `place_targets` replaces the unknown part (`AnyScoped`) of the targets of an adaptive place by `NotScoped`, if `adap_open` is false. `expand` leaves out exactly the scoped arenas of this body for it. Tracked targets stay, and an `ArenaRef` is never narrowed.

*Proof.* By induction over the steps of the program, for all activations on the stack at once. An activation starts with no scoped arena of its own, so the invariant holds. A step of the
running body that makes a `Ref` into a scoped arena of its own opens the state or is an error. If the arena belongs to an activation further down, the target came through that activation's pending call. If the
running body read it from a `Ref`, the invariant below was broken by an earlier step; otherwise it is a row of the table with an entry in the contract, which the contracts of the bodies in between
pass on, and the state of that activation is open when its call returns. Every other step keeps the set of targets of all existing `Ref`s, by preservation. The check of a step uses only facts about earlier steps, so nothing is assumed that it proves; the premise of a recursive
component is discharged the same way, by its first violation. ∎

*Joins.* `adap_open` is a may-fact: OR at a join, never cleared, so a path that lost the proof is not outvoted and a loop reaches the state its back edge brings. What was found before the state opened still holds for a value in a local of the body's own, because a
conversion does not move it. It does not hold for memory: a field, a variable a closure has the address of, and what a closure keeps may have been written since, so there `NotScoped` reads as unknown again.
An `ArenaRef` made from a `Ref` has the fact only as such a value. Writing an `ArenaRef` makes no `Ref` and opens nothing, so a field or a closure that takes the `ArenaRef` takes it as unknown from the start. An `Fn` closure that takes the variable by value is the exception: it only reads its captures.
What an object holds that a callee made is a snapshot of the call, so it is unknown too if the type of the object may hold an `ArenaRef`.

*Conf and SP.* Narrowing removes only targets that cannot occur, so a violation it hides would need one that can. `NotScoped` is no owner (`Observe`, `prove_owner`), it is disjoint from no arena, `target_pairs` and the root chain treat it as unknown, and it makes no result `FreshFree`. SP asks for the
same proofs as before.

*If the narrowing were wrong*, the damage would not be a leak only: Conf would accept a counted lease that outlives a scoped arena, whose `pop` then finds a count it does not own (S2), and the runtime aborts or destroys it under a live reference. Hence the fallback: whatever is not proven opens the state, which is the behaviour before #530.

*One object, two class names.* Facts about fields are kept by class instance, and compatible types can give one object two of them: a `P<closure>` where it is made is a `P<() -> i32>` in a callee. The flows say which: instances that meet in a flow of the program, and what these hold in one field, share a name for those facts (`verify::views`). A write to one of them reaches the facts about the other. Instances that never meet are never one object and keep their own names, also if their callables have one signature.

*Trusted.* The class table (`Body::classes`) is one for the whole program, built by the builder from the monomorphized classes; `RetOrigin::Fresh`, the planner's claim, is not trusted (RFC 0009 §10); the copy glue of closures, enums and elements keeps the type
(`value_ops.rs`, the flag comes from the element type, §17.0); and the type checker allows no assignment to a borrowed variable, so a callee cannot rebind one of its caller's; and it gives the kind `Fn` only to a closure that writes none of its captures. *Limits.* The rule is about references a body makes and types that flow. It does not say that every planner mistake is found: a write to an object through an `ArenaRef` that another object holds does not reach the facts about it (#543), a closure that a callee stores into an object of the caller is not known to the caller (#546), an object may still carry an `ArenaRef` into a scoped arena out of the body (#540), a promoted closure may carry an object of one (#542), what an object of a callee holds does not change with a later write (#544, closed here only for a reference made from a `Ref`), and a variable captured by address keeps an old target (#533; closed by RFC 0009 E2b for variables a closure has the address of, with two limits: a closure that writes a reference from a field, parameter, or call beside an unrelated scoped object is temporarily refused as tracked in #566, and an unproven target of a closure call only opens `adap_open` in `rev_adapt*`/`rev_nested*`). These are older than #530.
A reference made from a `Ref` that lies in an object with an `ArenaRef` field is unknown, so beside a scoped arena a valid program may be refused for it, as before #530 (#545). An `ArenaRef` read from a field stays unknown, so converting one beside a scoped arena is still refused (#532).
What a `CallClosure` may do is one answer for the program: one closure that captures a handle by address, or whose body converts something it was given or calls a closure itself, makes every `CallClosure` count as not proven. A recursive component that adapts has no contract, so its calls count as not proven too. A closure that a callee made and returned is judged as if it kept an `ArenaRef`, unless neither the callee nor anything it calls makes a closure that may hold one (`captures_refs_only`; a buffer counts as one that may, and so does calling a closure; an `ArenaRef` that an `Fn` closure takes by value does not). In these cases a function behaves as before #530.
*Cost.* A pair of types that are not one type is looked into once in a comparison, however deep the types are and however often they share their parts, and once for each body if the types that were compared fit. A comparison that fails is not remembered, but it is an error, and nothing is built then. The contract of a body has at most one entry for each parameter and one for "cannot name". Contracts are reached by name only, never walked, so a recursive component costs what its own members and their calls cost. A body is analysed at most twice in each phase of `Summaries::of`.
The audit of every source, the counterexamples to the type alone, and the mutations are in `docs/mir/data/530/`.

**Not here, by design**: planner rule P3 and `AdaptivePublication` (#387) choose placement; this verifier checks the result.
`RefKind::Back` (#388) changes which leases are counted; the `Weak` exemption above assumes today's classification. The
debug lease ledger and `BORK_LEASE_AUDIT` (#385) and the safepoint verifier (#390) are separate milestones: the
relocation exception's "cleared before the nearest safepoint" holds today because the grow emits no call between the copy
and the zeroing and no safepoint exists.

**Historical (superseded by #387/#388/#385/#390/#434/#436/#437/#438): was required before the cycle collector could be enabled** (each was a separate milestone):
planner rule P3 and `AdaptivePublication` (#387) so that placement is chosen rather than rejected; `RefKind::Back` and the
adaptive ABI (#388), which changes which leases are counted (the `Weak` exemption here assumes today's classification);
the debug lease ledger and `BORK_LEASE_AUDIT` (#385) as the runtime cross-check of this static proof; and the explicit
safepoint verifier (#390), which must re-check the relocation exception's "cleared before the nearest safepoint". Facts
across calls and per-field targets are deliberately conservative here and are the first precision improvements.
