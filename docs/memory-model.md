# Bork Memory Model

Bork manages memory with **hierarchical arenas** tied to curly-brace regions (`{}`). There is no garbage collector by default (an opt-in cycle collector exists for `Ref<T>`, see [references.md](references.md)): leaving a block resets that region’s arena in one shot.

## Philosophy

- Each meaningful `{ … }` region owns an arena: a list of **4 KiB pages** that grows on demand (see [arena-allocation.md](arena-allocation.md)).
- Allocations inside a region are a pointer bump on the current page; when nothing fits, the arena adds a page (or a separate block for requests over 2 KiB).
- Exiting the region resets the arena — instant bulk deallocation — and returns it to an **arena pool** for reuse by later regions.
- Loop bodies reset their arena each iteration so memory stays O(1) across iterations (same slab, no pool round-trip required).
- Cross-region data flow uses **Copy** (primitives), **Shared** (parent `val` reads), or **Move** (`var` / explicit consume / escape). No dangling pointers into a dead arena.

The 4 KB size matches common OS/database **page** granularity so hot working sets stay cache-friendly in native codegen (`codegen` feature).

## Stack / registers vs arenas

```text
  CPU / stack frame                    Arena for block B
  ┌─────────────────┐                  ┌──────────────────────────┐
  │ return addr     │                  │ [====allocated====]....  │
  │ locals (scalars)│ ──pointers───►   │ bump ──┘                 │
  │                 │                  │ pages of 4096 bytes      │
  └─────────────────┘                  └──────────────────────────┘

  leave B  ──►  arena.reset()  ──►  slab returned to ArenaPool
  enter C  ──►  pool.acquire() ──►  often reuses B's slab (if C is not live with B)
```

Scalars and control live on the stack/registers. Heap-like payloads for a region live in that region’s bump buffer.

### Arena pool

Released arenas go on a free list (`ArenaPool`). Nested live regions keep distinct arenas; sequential siblings `acquire` recycled ones. `release` resets before parking; extra pages are kept as spares inside the arena.

## Copy, Shared, and Move

| Kind | Cross-arena behavior |
|------|----------------------|
| **Copy** | Non-null primitives (`Int`/`i32`, `bool`, `unit`, …). Reading from a parent arena duplicates the value; parent stays live. |
| **Shared** | Parent **`val`** of a non-Copy type. Child observes the value in place (stack nesting: parent outlives child). Parent binding stays live. |
| **Move** | Parent **`var`** of a non-Copy type (required), or explicit `move` / future escape into a longer-lived arena. Ownership transfers; parent binding is **Moved** (unusable). |

`class` is the only record declaration: `class Point { x: i32 }` is constructed with `Point(1)`. Class values are not Copy and have no structural equality. Fields are mutable even through a `val` binding; `val` fixes the binding, not the instance's fields. `ArenaRef<T>` handles can be copied without copying their class targets.

```text
Parent A (val s)                   Child A'
┌──────────────────┐               ┌────────────┐
│ s  ──────────────┼── Shared ────►│  reads s   │  OK: A outlives A'
└──────────────────┘               └────────────┘
```

Moving a `val` *into* a shorter-lived child is rarely useful; Shared is the default. Explicit `move (s)` on a `val` is still allowed when you want to consume it.

Move does **not** punch a hole in the parent arena. Old bytes stay as unreachable dead storage until the parent arena resets. The compiler marks the **binding** dead so use-after-move is a hard error.

```text
Parent A                         Child A'
┌────────────────────┐           ┌────────────────────┐
│ … | S (dead slot) | … │         │ S' (live)          │
└────────────────────┘           └────────────────────┘
     binding S invalid                 only S' is usable
```

## How to transfer ownership (`move`)

Everyday style — **expression** and **call-site** `move` (no extra braces):

```bork
fun f(var a: String, var b: String) {
    // a and b owned here
}

fun main() {
    var s: String = "xxx"
    var owned = move s

    var x: String = "X"
    var y: String = "Y"
    f(move x, move y)
}
```

Rules:

- Non-Copy **`var`**: always write `move name` on assign RHS and call args when passing a **named binding**.
- String literals and other **fresh expressions** into `var` parameters do **not** need `move` (e.g. `f("hello")`).
- Bare `name: Type` params are **`val`**; use `var` when the callee should own.
- Passing a non-Copy **`val`** into a `var` parameter also requires `move`.
- `f(x)` with non-Copy **`var`** `x` is an error — use `f(move x)`.

(`Int` and other Copy types do **not** need `move` to cross arenas — they **Copy**. Parent `val` of a non-Copy type may cross as **Shared** without `move`.)

### Regional `move (…)` / `move { … }`

Regional `move (a, b) { … }` is for **multi-capture** blocks and **trailing closures** after a call. Names in the capture list are already Local inside — do **not** write `var t = move a` for those.

The examples below use two non-Copy locals:

```bork
var a: String = "A"
var b: String = "B"
```

Each regional shape works as a **statement block** or as a **trailing closure** after a call.

### 1. Explicit capture list — `move (…)`

Name exactly what leaves the parent. Listed names become **Moved** in the parent; they live in the child arena.

```bork
move (a, b) {
    // a and b are Local here
    val x = a
}
// val y = a  → error: use after move
// val z = b  → error: use after move
```

Move only one:

```bork
move (a) {
    val x = a
}
// a is Moved; b is still live in the parent
val keep = b
```

### 2. Explicit empty list — `move ()`

No inference. Nothing is moved. Useful when you want a move-region *shape* without consuming parents (or to opt out of inference).

```bork
move () {
    // a and b stay in the parent
    // val t = a  → error: var String is not Copy; need `move` or use a `val`
}
```

Same idea on a trailing closure:

```bork
action(1, 2) move () { x, y ->
    x + y
}
```

### 3. Omitted list — `move { … }` (inference)

Omit `(…)` entirely. The compiler moves every **live, non-Copy** parent local that the body **references** (free vars). Copy bindings are skipped. Names never mentioned stay put.

```bork
move {
    val t = a
    // only `a` is referenced → only `a` is Moved; `b` stays live
}
val still_ok = b
```

Both:

```bork
move {
    val x = a
    val y = b
}
```

Trailing closure with inference:

```bork
action(1, 2) move { x, y ->
    // references `a` → moves `a` (and any other non-Copy free locals used here)
    a
}
```

### Statement block vs trailing closure

| Form | Statement | After a call |
|------|-----------|--------------|
| Explicit | `move (a, b) { … }` | `f(…) move (a, b) { params -> … }` |
| Empty | `move () { … }` | `f(…) move () { params -> … }` |
| Inferred | `move { … }` | `f(…) move { params -> … }` |

Ordinary (non-`move`) nested `{ … }` and non-`move` closures do **not** transfer ownership. A child reading a parent **`var`** of a non-Copy type is an error unless you `move` it or borrow it with `&`. A child reading a parent **`val`** non-Copy is **Shared** (no `&` required).

### Closure environments

A closure is a pointer to an **environment** `{ code pointer, captures… }` (RFC 0007). Where the environment lives follows the closure's kind:

| Closure | Environment | Captures |
|---------|-------------|----------|
| No captures | a constant (no arena) | none |
| Plain, reads only (`Fn`) | the current region's arena | copies of the values |
| Plain, assigns (`FnMut`) | the current region's arena | the **addresses** of the outer variables |
| `move` | the current region, or the **result sink** when the function returns a closure | owned: numbers copied, a `String` or array copied into that arena (so it outlives the callee) |

An object with closure fields that is referred to past its scope (`val r: ArenaRef<H> = H(g)`, then `r` leaves the function) keeps what those closures need: its arena is made when the first of them is built and holds the captured objects, the environments and the object. That holds for objects of numbers and for literals capturing numbers, such objects and such closures, all built in one block with the holder, each used by nothing else than that holder or literal. Otherwise, as for a parameter, a call result, a `String` or a reference among the captures, the environment stays where it was and the program is refused if that arena ends first (#574, #575).

A plain closure that captures anything holds borrows, so it cannot leave the region of what it captures (no `var`, field, array element or return). A `move` closure can: its environment goes to the caller's arena through the same result-sink convention as a returned `String`. A capture that needs a registered drop (a `Ref`, a `Vec` of them) is released with that arena, also if the closure is an `FnOnce` that is never called.

### Borrow (`&`)

Two related ideas:

1. **Use-site** `&name` — borrows a `var` from an outer region for the current region. The owner stays live. Payload is not copied. The borrow ends when the region ends.
2. **Type** `&T` — marks a **parameter** or **`val` local** as that borrow (see table below). You still *create* the borrow only with `&name` at the expression or call site. `&T` is not allowed on fields, `var` locals, or return types.

**Status:** use-site `&name`, `&T` parameters, index/slice through `&[T; N]`, and call-site re-borrow from nested `if` / `while` / `for` are implemented. Returning `&T`, fields, and `&mut` are still out of scope (see [plan](superpowers/plans/2026-09-25-reference-type-and-borrow-hardening.md)).

#### Views and locals

- `val b = &a` binds a view in the current region. `b` dies with that region. `val b = a` without `&` is still an error for an outer `var`.
- `var b = &a` and `var v: &T = …` are errors: a borrow is not `var` ownership.
- `var c = b` and `move b` are errors when `b` is a view. `val d = b` reborrows the same view until the region ends.

#### Arrays in child regions

| Action in child / loop | Outer `var a: [T; N]` |
|------------------------|------------------------|
| Read element | `val b = &a` and `b[i]`, or `val r = a[lo..hi]` and `r[i]`; bare `a[i]` in the child **errors** |
| Write element | `a[i] = v` or `(&rw a)[i] = v` (mutation of outer `var`, not a move into the child) |
| View `val b = &a` | read `b[i]` OK; `b[i] = v` rejected (`b` is `val`) — write through the `var` (`a[i] =`) or an `&rw [T; N]` parameter |

`&` binds looser than indexing: `&a[i]` is not a borrow of `a`.

#### Function parameters: `T` vs `&T`

| Formal | Call site | Callee may |
|--------|-----------|------------|
| `p: [T; N]` or `var p: String` | `move` outer `var` (or fresh value) | Own the binding for the call; mutate if `var` |
| `p: &[T; N]` | `&outerArray` only | Read `p[i]` and **index-assign** `p[i] = …` (mutates owner’s buffer) |
| `p: &String` | `&outerString` only | **Read only** — observe bytes in place; no reseat/replace of the string binding (no `&mut String` in v1) |
| `val p: String` (no `&`) | bare name from parent `val` | **Shared** read |

Reference parameters show **Borrow ← …** in arena dumps and LSP when the callee uses the owner across a nested control-flow region (`if`, `while`, `for`, or a plain child block).

#### Re-borrow inside control flow

A `&T` **parameter** (or other **view** binding) lives in the function’s root arena. Rules:

| Action in a nested region (`if` / `while` / `for` / `{ }`) | Allowed? |
|------------------------------------------------------------|----------|
| Call `f(&param)` when `f` takes `&T` | **Yes** — pass-through re-borrow for the call only |
| Recursive `qsort(&param, …)` inside `if` | **Yes** (same rule) |
| `val local = &param` (new view in the child arena) | **No** — cannot lift the borrow into the child |
| `return param` / `return &param` | **No** — borrow cannot outlive the function body |
| Assign into an outer `var` / field with a view | **No** |

Bare `f(param)` without `&` when the formal is `&T` is still an error (`cannot move borrow …`).

A `var` formal `[T; N]` requires `move` at the call site. Passing `&outer` is a type error unless the parameter is written `&[T; N]`.

`&rw T` is the editable borrow (RFC 0003 section 5). It is a distinct type from `&T` with the same representation (a pointer to the owner's storage); every restriction in this section applies to it, and one call cannot borrow a name twice when one of the borrows is `&rw`. Element writes through a borrow need `&rw`, and `&rw` can only borrow a `var` (RFC 0003 section 5).

### Loops

A `for` body runs many times at runtime, but ownership of an **outer** binding can be transferred only once. Moving a name that lives **outside** the loop is a compile error:

```bork
var a: String = "A"
for (i in 1..10) {
    move {
        val t = a   // error: cannot move `a` inside a loop
    }
}
```

Moving something **created inside** the loop body is fine — each iteration gets a fresh local:

```bork
for (i in 1..10) {
    var a: String = "A"
    move (a) {
        val t = a
    }
}
```

### What is *not* a move

| Situation | What happens |
|-----------|----------------|
| Read parent `val` non-Copy in a child | **Shared** — parent stays live |
| Read parent Copy (`Int`, …) in a child | **Copy** — parent stays live |

Named non-Copy sources nested inside constructors still follow the same rule: `var x = Some(s)` / `f(Some(s))` require `move s` when `s` is a `var` (or the destination/`var` formal demands ownership). Literals and other fresh values do not.

### Quick reference with `a` and `b`

```bork
fun main() {
    var a: String = "A"
    var b: String = "B"

    move (a) {            // explicit: only a
        val x = a
    }
    // b still usable
    move {
        val y = b         // inferred: moves b
    }
}
```

## Nested braces

Pure wrappers like `{{{{ stmts }}}}` collapse to **one** arena. Dumps annotate compaction, e.g. `MainBlock (compacted 3 braces)`.

Control-flow regions (`fun`, `if`/`else`, `for`, closures, non-trivial blocks) stay separate arenas.

## `--dump-arenas`

Inspect the compile-time arena tree:

```bash
cargo run --quiet -- path/to/file.bork --dump-arenas
# or: bork --dump-arenas path/to/file.bork
```

Example shape:

```text
Arenas
└── fun main
    ├── accumulator [Local]
    ├── threshold [Local]
    └── ForLoop
        └── Closure (move)
            └── acc [Moved ← fun main]
```

Labels:

- **Local** — declared in this arena
- **Copy** — read from a parent arena via Copy (primitives)
- **Shared ← …** — parent `val` observed in place
- **Borrow ← …** — `&T` view used from a nested region (typically `&param` at a call site)
- **Moved ← …** — ownership transferred from a parent (parent binding dead)

### Editor

In Cursor/VS Code with the Bork extension:

- Invalid moves show as diagnostics
- Hover a binding for arena + ownership
- Command **Bork: Dump Arenas** (`bork.dumpArenas`) prints the same ASCII tree

## Native codegen and region schedule

With the `codegen` feature, LLVM lowering uses per-region bump arenas (`bork_runtime`). Released slabs are kept on a **per-thread** pool (`thread_local`); there is no global mutex on `bork_arena_push` / `pop`. Ownership and arena layout are validated in `sema`; `mir::build` (`src/mir/build/`) consumes the arena report in lockstep with the typed HIR, and `src/codegen/llvm/lower.rs` lowers the resulting MIR (`bork build --emit-mir` prints it; see [mir/example.md](mir/example.md)).

**Function exit and early `return`:** each `return` emits `bork_arena_pop` for every arena that is still open on that path. Fall-through at the end of the body and other exits emit their own pops on their paths. The compiler keeps the open-handle list across `return` unwinds so a later exit on another path is not skipped (without this, function-root arenas leaked ~4 KiB per call when a body had both an early `return` and another exit).

**Object file:** `bork build` runs the LLVM `default<O3>` pipeline (plus `mergefunc`, `function-attrs`, `globaldce`) before writing the object. Set `BORK_DUMP_IR=/path/to/file.ll` to write unoptimized module text before that pass (useful for counting `bork_arena_push` / `pop` per block).

**Sema vs codegen push:** the arena dump tree still has a child node for every region site (blocks, loops, `if` branches, …). After monomorphization, `mir::plan::stamp_push` sets `ArenaNode.codegen_push` from the MIR of each instance: codegen calls `bork_arena_push` only when that flag is true (function roots always push; closure regions never push — a closure is its own function after monomorphization, with its own root). A `{ … }` that only holds scalars and no sink allocation therefore has a report node but no extra runtime arena — matching the “no alloc in this region” optimization.

The sections below describe behavior that is **implemented today** for avoiding redundant cross-region copies while keeping the **no-GC, region-scoped borrow** model (not a full Rust-style borrow checker; see **Borrow** above and **Not planned**).

## Assign-up, sink allocation, and escape

Goal: owned payload for a **sink** (assignment target, `return`, or builtin `concat`) is bumped in that sink’s arena even when the expression is evaluated lexically inside a shorter-lived child region. Sema, `mir::build::sinks`, MIR lowering, `promote`, and the escape passes (`mir::escape`, `escape.rs`) cooperate on this; see also [language.md](language.md) for surface rules.

### Assign-up (mutate outer `var` from inner region)

- **Rule:** `outer = rhs` (or field assign to an outer `var`) where `outer` is bound in an **ancestor** arena is **mutation of the outer binding**, not “use of outer `var` inside the child” (no false “move into `Block`” on the LHS).
- **Sema:** assign to a binding in a strictly older region is allowed for `var`; the RHS is still checked for move/Copy. The RHS transfer sink is the **outer binding’s arena** (`sema/walk.rs`).

```bork
var outer = "a"
{
    var inner = "b"
    outer = move inner
}
```

### Sink allocation

- **Rule:** for `sink = rhs`, `return expr`, or `concat(…)` used as that value, owned **String** bytes for the result are allocated in **`arena(sink)`** while lowering runs, even inside a nested `{ … }`.
- **Not:** every sub-expression in `rhs` uses the sink (that would bloat the parent with temporaries). Only the **stored/returned** owned value uses the sink; callee bodies keep their own regions.
- **MIR:** the sink is an explicit arena operand on the allocating op (`ArenaTarget`, RFC 0006 §3.1): the destination's home arena on assign, the caller's result arena on return. Operand and call-argument lowering leaves temporaries in the current region.

Examples:

- `outer = "literal"` in a child block → descriptor target in `outer`’s arena.
- `return s` for a parameter or a local whose bytes already live at function depth (e.g. a string literal initializer); `return "literal"` uses constant storage.
- `return move s`, `return concat(…)`, and inner-region `return` of owned strings are rejected until a caller-owned return arena exists (see **Still open**).

### `stringFromUtf8`

- The bounds check runs first and aborts on a bad range. UTF-8 validation runs next, before any allocation, so `None` never grows the arena.
- A valid range is copied with one `arena_alloc` in the current sink (the same rule as `concat`), so a copy made in an inner block into an outer `var` lives in the outer arena.
- Returning its result, directly or through `Some`, `!!`, `?:`, `if`, or a local, is rejected by escape analysis.

### `concat`

- Builtin `concat(a, b)` allocates **one** result buffer in the current sink arena (two `memcpy` from arguments). No separate call-scoped temp arena type yet; argument strings are read in place (Copy/Shared/move as usual).
- Typical use: `outer = concat(left, right)` in a child block → result in `outer`’s arena.

### Declaration sinks (`mir::build::sinks`)

- **Problem:** `var inner = …` in a child, then `outer = move inner` — without a declaration sink, initialization runs in the child arena and move copies on assign.
- **Implemented pattern:** linear siblings in one block — `var inner = <eligible init>` immediately followed by `outer = move inner`, where `outer` is already in scope (parameter or earlier `var`). `sinks.rs` (`outer_hoists`) gives the declaration of `inner` the sink `Outer(outer)`, so MIR initializes it in `outer`’s arena.
- **Eligible inits:** string literals, calls (including `concat`), and class/enum constructs.
- **No declaration sink:** conditional escape, loops, closures, multiple sinks, or `outer` not visible — use **`promote`** or restructure.
- **Result sink (class/enum objects):** a `val` of a class or enum (construct or call) that is stored in, or itself returned by, **any** `return` of the function, in the top-level block or nested in `if` / `else`, `when` arms or loops, is allocated in the caller's result arena (`Sink::Result`, `result_hoists`), so the returned value does not point into a freed arena. This costs the caller's arena the object on paths that do not return it. A `val` declared **inside a loop body** gets no result sink (it would add one object per iteration), so returning it, or storing it in a returned object, is rejected: declare it before the loop. `val a = A(..); return a` counts (only a `val` initialised by a construct; `var`, aliases and call results do not), and `return move a` passes the object's handle to the caller's result arena (the declaration gets the same sink). Any other local object stored in a returned construct is rejected by `mir::escape` (it would dangle).

### `move` of an object

`move x` of a class object or an enum (also behind `T?`) **passes the handle**; it never copies, because a copy would leave the fields pointing into the source arena. That is only sound when the object was allocated where its new owner lives, which `sinks.rs` arranges for exactly two shapes: `outer = move inner` as the statement right after `val inner = ...`, and `return move a`. Any other `move` of an object whose declaration has no sink in the destination (a move in a branch, into a field, with a statement between the declaration and the move) is a lifetime error: `bork check` reports it as "freed before the value that stores it" (`mir::escape`, from the `move-escapes-arena` capability the builder raises). An array of `Ref` is copied with each `Ref` cloned and rehomed, like a `Vec`.

### Storing through a borrowed array

`buf[i] = value` where `buf` is a `&rw` array parameter (or an alias of one) and `value` is a `String`, an array or a `Ref` is rejected (`borrowed-store-escapes`, #255): a text or array descriptor does not name the arena that holds its bytes, so the value would be allocated in the callee's arena and dangle after the call. Scalars are fine. Build the value in the caller and pass it in. The same holds for a `var` that only views an array it does not own, `var a = h.items` or a slice of it (#500): use `val v = h.items` and `var a = move v` to get a copy. A variable captured by an `FnMut` closure is the same variable on both sides, so the view and the store may be in different functions (the function and a closure, two closures, a nested one) and in any order: the pair is rejected. Reading a view, from a closure too, is fine, and so is a view nobody stores through. The check does not follow control flow: a store that only ever runs before the view is taken is rejected as well.

### `promote`

- **Syntax:** `promote name` (expression).
- **Rule:** deep-relocate owned payload into the arena of an outer **`var`** you are assigning to, then invalidate the source (move semantics). Valid only when sema provides an assign **transfer sink** into that outer binding.
- **Not implemented:** `promote` on `return` (return is not a sema sink); returning moved or concatenated strings is not supported yet.

### Arrays `[T; N]`

- Surface types carry the length **N**; runtime shape is still a descriptor `{ ptr, len }` with `len == N` for values of that type. Elements live in a contiguous buffer in the array value’s home arena (the arena active when the array was created, or the assign sink for `outer = …`).
- **Whole-array** `move` / `promote` / assignment requires the same `[T; N]` on both sides.
- **Slice** `a[lo..hi]` with compile-time literal bounds has type `[T; hi - lo]`. Codegen uses that **N** as the descriptor length and points into the same buffer (no copy). It does not emit a runtime bounds abort: typeck already rejected a slice that does not fit in the receiver. Escape rules treat the slice like the receiver array: it must not outlive the arena that owns the buffer.
- **Index read:** Copy elements copy by value. A `String` element is **Shared** (a view of the array buffer), whether the array binding is `val` or `var`. The index is a runtime `i32`, so an out-of-range index aborts. Indexing applies to `[T; N]` and to **`&[T; N]`** (the element type is `T` in both cases).
- **Index assign:** `a[i] = v` on a `var` `[T; N]` writes element `T` (Copy or `String`). Inside a callee, `p[i] = v` for `p: &rw [T; N]` mutates the owner’s buffer; a `p: &[T; N]` is read-only. `val` arrays reject assignment. Non-Copy elements use the array binding’s arena as the assign sink (`move` / `promote` as for whole-binding assignment). Out-of-range index aborts like a read.

### `Vec<T>`

- Growable array, an `opaque class Vec<T>` written in Bork in the prelude (`src/prelude/vec.bork`) on `Buf<T>` and the unsafe primitives (#285). Create with `Vec::<T>()` or `Vec::<T>(capacity)`; methods `push`, `pop` (`T?`, or the `Ref` itself), `get`, `set`, `len`, `capacity`, `clear`, plus `v[i]` and `v[i] = x`. Elements are Copy types, non-null `String`, `ArenaRef<T>` and `Fn` function or closure types (not `FnMut` or `FnOnce`, which have one owner); a class object is stored as `ArenaRef<T>`, never inline.
- A value is an object handle to `{ buf: Buf<T>, n: i32 }` allocated in the owner arena. Only `buf` moves on growth: the new buffer is allocated in the object's own arena and the old storage is freed back to it (the old `Buf` is dead afterwards); for `Vec<ArenaRef<T>>` the old slots are zeroed and stay until the arena dies (#362). `Vec::<T>()` starts with capacity 0 and the first push allocates 4 elements, then capacity doubles. `Vec::<T>(n)` allocates `n` elements up front (growth then doubles from `n`); `n` is an `i32` and a negative value aborts, like an out-of-range index. `capacity()` reports the current capacity.
- Mutating methods need a `var` (or a `&Vec` parameter). Index reads and methods borrow the vector like an `&T` argument, so they work inside loops without `move`.
- `move` / `promote` copies the vector into the sink arena: `String` bytes are copied and each `Ref` is cloned and rehomed, so its edge kind is recomputed for the new owner. The source binding is moved and cannot be read afterwards, but its allocation remains until its arena dies, like `copy_array_into_arena`.
- A buffer of `Ref`s is zeroed when allocated and registers one drop (`bork_buf_drop_refs`) that releases every non-`None` slot; growth moves the handles and zeroes the old slots, so nothing is released twice. A per-slot drop would dangle because the buffer moves on growth.
- A `Vec` can be returned (`return v` of a `val v = Vec::<T>()`, or `return move v`): a returned declaration is allocated in the result arena, any other `Vec` is copied there with `cap = len`. A `Vec` is otherwise allocated where it is declared. `&v[i]` / `&rw v[i]` is a view of the slot; while it is live (`mir::borrows`, last use) `v` cannot be pushed to, popped, cleared, set, moved, assigned or borrowed `&rw`, because `push` moves `buf`. `Ref` and scalar elements cannot be borrowed.

### Nullable (`T?`)

`T?` is `Option<T>` (#54), so a nullable is an enum slot `{ i32 tag, payload }` allocated like any enum value (see "Enums" in [language.md](language.md)).

- **`None`** allocates a tag-only slot in the sink arena; **`Some(x)`** allocates the slot and copies an arena-backed payload (a `String`, an array) into it, so a payload is owned by its slot.
- **`?:`**, **`!!`**, and **`?.length`** read the tag and then the payload; they add no ownership beyond their operands. `move` / `promote` of a nullable copy the slot and its payload into the sink arena.
- The old inline forms (a null pointer for `String?`, `{ i1, T }` for scalars) are gone; a niche layout for `Option` is a possible later optimisation.

### Escape analysis

- After typecheck, `frontend::check` runs the escape passes: `escape.rs` (depth rules, with the return-form rules in `return_rules.rs`) and `mir::escape` (object lifetimes, on MIR). They apply the same sink rules as MIR lowering. Diagnostics use phase **Ownership** (LSP sees them without `codegen`).
- Rejects, among others: assigning a string built in an inner region to an outer `var` without a sink or `promote`, `if` branches that yield a moved string as the `if` value, returning a `String` from an inner region, and `return move` / `return concat(…)` until return-arena codegen exists.

### Generic bodies (pre-mono)

A generic function is checked for ownership once, before it is specialised, with each type parameter opaque (`Param`). Here `T` means a Bork type parameter, unlike the placeholder `T` in the borrow sections above.

- An opaque value is **move-only**: never Copy, so `val y = move x` followed by another use of `x` is rejected like any other use after move. `&T` borrows are allowed within a region.
- Facts that need a concrete type (layout, drop, handle clone, whether the bytes sit in an arena) are **deferred to monomorphization**. Until then `escape` assumes the most restrictive instance, `String`: `return move x` and an inner-region value returned or assigned outward are rejected for `T` exactly as they are for `String`.
- Consequence: a body accepted pre-mono is accepted for every instantiation. This is conservative, so some bodies that would be fine for `i32` are rejected. `tests/generic_ownership.rs` checks it for `i32`, `String`, a class and `ArenaRef<Class>`; generic code still does not compile (`codegen_gate`).

## Managed `ArenaRef<T>` / `Ref<T>` and dynamic arenas

The full reference guide, including all `RefKind` cases, the adaptive `Ref<T>` and Mermaid diagrams,
is [references.md](references.md). Everything below about handles applies to both `ArenaRef<T>` and `Ref<T>`.

Lexical arenas still bulk-free on scope exit. A `ArenaRef<T>` that must outlive that scope is planned **before** the object is allocated:

- The target arena is dynamic. Its control block is stable; the payload slab can return to the pool.
- Arena ids are monotonic. A persistent strong edge points from an older arena to a newer one. A back-edge is weak for `ArenaRef<T>` (a counted `Back` lease for `Ref<T>`), unless the target is the same arena (`Arena`) or an ancestor (`Borrow`).
- A dynamic arena under a lexical parent is allowed only when every owner stays inside that parent. Otherwise the arena is a sibling under the process root. The child payload ends before the parent slab is recycled.
- `Ref` values are tagged handles, not raw pointers. `None` and an expired weak observe as absent. `if val`, `when`, and `?.` pin the target for the guard and copy owned `String` / array results out before the pin drops.
- A reference that is the value of an `if`, a `when` or an `if val` is what the same code gives without the block: `val r = if (c) { o.peer } else { None }` holds the object of `o.peer` as `val r = o.peer` does, also when `o` was a name of the block (RFC 0008 §5.5, #591).
- In a loop `return take(k)` makes the handle for the result of the function. `val t = take(k)` makes it for the iteration, which is younger than the object: an `ArenaRef` is weak there, and `return t` gives `None` if it was the last handle. With `Ref` both give the object. The same holds if the function returns the other kind.
- `y.at = take(k) ?: other()` asks whether the left side is there before the handle for `y` is made, if the compiler can tell that `y` is younger than the region the statement stands in: a literal of that region, by name. It cannot for a `y` that came from a call, a closure or a field, or that is observed. There the handle is made for `y` at once; if that is younger than the object and nothing else holds it, the left side is `None` and `other()` runs. `val l = take(k)`, then `y.at = l ?: other()`, does not depend on that.
- Safe navigation of a class field requires `ArenaRef<T>`; ordinary or nullable class handles cannot use `?.` for field access. Nullable strings and arrays retain their separate nullable `.length` rules.
- A callee's lexical arena is a child of the caller's current arena. An owned `String`, array, or `Ref` return is rebased into the caller-supplied sink, so it survives the callee `pop`.
- Record-owned String and array fields are materialized into the record's arena. Ref-array copies clone each handle and register one drop per destination slot. Drop of `Ref` slots, including record fields and `[ArenaRef<T>; N]` elements, runs before the owner arena recycles its payload. Cycles through counted `Ref<T>` back edges are collected only by the opt-in collector (`BORK_ADAPTIVE_GC=tracing`, `rc` or `rc-hybrid`, off by default, no public `collect()`); `ArenaRef<T>` cycles cannot form because back edges are weak.

### What an object keeps

An object keeps the objects built into its fields, also where it leaves the function or the block: their arenas are rooted in its arena. A root is released only with the arena that owns it, so **an object replaced in a field stays until the holder ends**. In a loop of `b.n = N(i)` that takes an `ArenaRef<N>` each round, the peak is 208 bytes after 10 rounds and 1648 after 100; without the `ArenaRef` the same loop holds 1648 bytes too. The same holds where the content is read out of a temporary object: the temporary stays with what the field took from it. In `h.f = mk(k).f`, a hundred writes hold 3248 bytes for an object field and 6480 for an `Option<ArenaRef<N>>`, where the field used to point into freed memory. Only the current content has to stay. The rest is a limit of the current arena model, not a cost the language asks for, and is to be judged again with the arena topology work after [RFC 0009](rfcs/0009-mir-analysis.md). 

An object made *after* what it holds cannot keep it by a root, because the content's arena is the older one. Where the object outlives its block and takes a `val` that this body built, with no arena made since, it is built in that `val`'s arena instead: in `val n = N(5); val b = Box(n)`, whatever keeps `b` keeps both. No dynamic arena lies between the two in the age order, so references count as they would have; a reference held by a block opened in between may be weak where it was strong, which `strongCount` shows and nothing else does, since the content's arena outlives that block. The two share an arena, so `strongCount` of a reference to either counts the references to both, and each stays while the other is held by a counted reference or another root (a weak `ArenaRef` keeps nothing alive).

Nothing moves where the content is a parameter, a result, a field read or one of two different names, or where an arena, a call or a loop lies between the `val` and the object. Nor in a function that returns an object, or for content that may hold a reference or a closure, unless the content is kept that long already. There the object does not keep what it holds: such a program still reads freed memory where the object outlives its content (#574, #575). These exclusions are about one content value. A constructor that takes one such `val` next to a call result, a field read or a choice, as in `Two(n, mkn(1))`, is still built beside the `val`, and this rule covers the `val` only.

### `strongCount` / `weakCount`

- Diagnostic builtins: `strongCount(r): i32` and `weakCount(r): i32` for a `ArenaRef<T>` `r`. They read the strong and weak counters of the arena `r` points into; `None` reads as 0. The argument is released before the read, so the temporary copy of `r` is not counted.
- The counters belong to the arena, not to the `Ref`: every `Ref` to objects in that arena shares them, and `weakCount` also counts child arenas created under it. Compare differences against a baseline taken in the same program rather than absolute values. `programs/build/vec/ref_counts_across_arenas.bork` does this for a growing `Vec<ArenaRef<T>>` moved between older and newer arenas.

## Not planned (and not on the roadmap here)

- **Field-stored** `&T` and **`&mut T` as a type** (exclusive/reseat borrows).
- **`return` of `&T`** or storing a borrow in a class field.
- **`&mut String`** and mutating string contents through a shared `&String` (v1: `&String` is read-only).
- Implicit deep copy on every cross-region read (use **Shared** for parent `val`, **move** / **promote** for ownership).
- Storing borrows from a **child** arena into a **parent** field (parent must own bytes in its arena or observe parent `val` via **Shared**).

## Still open

| Topic | Notes |
|-------|--------|
| Caller-owned return arena | `return move`, `return concat`, and other returns that would bump in the callee arena before `bork_arena_pop`; needs a hidden `ret_arena` (or equivalent) from the caller. |
| Call-scoped temp arenas | General calls may still allocate scratch in the current region; only sink results and `concat` are specialized today. |
| `promote` on `return` | Would need a return transfer sink in sema + codegen. |
| Declaration sinks beyond linear siblings | Use-def / definite escape for more patterns; else `promote`. |
| `memcpy` elision | When a declaration sink already placed bytes in the target arena. |

### Chained presence guards

`if val (a = reference, b = a.next, ...)` uses one `IfValSome` region for
all successful observations and the body. The first RHS is evaluated in the
surrounding region; subsequent RHS expressions are evaluated in the success
region. Each stage uses the existing runtime observe operation, pins the target
before dropping its temporary Ref handle, and registers cleanup only on success.
Failure of a later stage pops the shared region before entering `else`; failure
of the first stage has no success region to pop. Normal completion and early
`return`, `break`, or `continue` release every active observation through the
existing unwind path. Owned results are materialized into the outer sink before
cleanup. Target arenas remain separate; a longer header adds observation slots,
not success arenas or object copies. Conditional moves of outer owners are
checked conservatively across executed prefixes.

## Type capability queries

Copy, handle-clone, move-only, needs-drop and contains-borrow are answered in one place, `src/ty/caps.rs` (`TyCtx::is_trivially_copy`, `is_handle_clone`, `is_move_only`, `contains_borrow`, `TyCaps::needs_drop`). A `ArenaRef<T>` is never trivially copy: copying it is a refcount operation. `is_managed_ref` answers the shape question (is this a `ArenaRef<T>`), `is_handle_clone` the ownership one. `is_move_only`, `contains_borrow` and `needs_drop` are defined for #62 and #61 and have no callers yet. Drop glue is chosen in one place, `src/codegen/llvm/glue.rs`: `enum_drop_glue` (tag-switched, one function per enum instance with `Ref` payloads) and `vec_drop_glue` (one `bork_vec_drop_refs` per `Vec<ArenaRef<T>>` header). A type with no inline `Ref` gets no glue at all (IR-tested). Nested class and `Vec` fields need no recursion: each is its own arena object that registers its own drop. A generic `T` is move-only, maybe-droppable and not handle-clone.

## Generic code and regions

Escape and memory planning run on the generic program, with a type parameter judged as its strictest instance (`String`). `bork check` then runs the same planning on every instance (`mono::check_instance_regions`), exactly as `bork build` does, so the two agree. A diagnostic found in an instance, or an instantiation that makes an ill-formed type (`ArenaRef<i32>`, `Vec<P>`), carries a **note** (`Diagnostic::notes`) pointing at the generic definition. The CLI prints it as `file:line:col: note: ...`, the LSP appends it to the message.

A `Vec<ArenaRef<T>>` inside a generic structure (`Node<T>` with `kids: Vec<ArenaRef<Node<T>>>`) is classified like any other: a slot is strong when its vector lives in an arena older than its target, weak otherwise, and `promote` into an outer arena rehomes each slot (`programs/build/generics/tree_regions.bork`). `move` of a class object, generic or not, passes the handle under the rules in **`move` of an object** above.

### Negative suite for generic memory misuse

`programs/check_fail/generics/` pins what generic code may not do: moving a `T` twice (`move_twice_string_instance`, `use_after_move`), returning a borrow (`return_borrow_param`, `return_borrow_local`), storing a borrow in a generic type (`borrow_in_box_generic_fn`, `borrow_type_argument_*`), letting a region-local generic object escape (`escape_local_without_move`, `escape_after_move`), and a `Ref` to a non-class (`ref_of_non_class*`). Each file states the message with `// diag:` and the exact position with `// at: LINE:COL` (and `// note-at:` for the generic-definition note). `programs/build_fail/generics/promote_class_object.bork` records the one rule that only the build enforces: moving a class object out of its region.
