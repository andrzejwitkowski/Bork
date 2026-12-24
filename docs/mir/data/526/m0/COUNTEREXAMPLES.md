# #526: what must not be optimized, and how K and WORK really work

Three findings of M0. The first two are permanent negative tests in `crates/bork_runtime/src/arena/rehome_store_tests.rs`. They run the sequence without its rehome where it is **not** equivalent. If one of them starts to pass with equal results, the runtime has changed and the proof has to be read again.

## 1. The plain class: `Strong` -> `Weak`

`x.f = move r`, where `r: Ref<T>` goes into a field of type `ArenaRef<T>`, the owner of the field is newer than the target, and `r` holds the last lease.

| step | today | without the rehome |
|---|---|---|
| before the store | rehome makes a `Weak` handle, then `r` is dropped: **the target dies** | - |
| store | finds the target gone, writes **`None`** | the target is alive, writes **`Weak`** |
| end | | `r` is dropped: the target dies, the slot is an expired `Weak` |
| the control of the target | freed | **kept until the slot goes** |

`isNone` answers the same, but the slot is another handle, the target lives longer, past the drop of the old value, and its control block stays.
In the adaptive class this cannot happen: a handle to a newer or older target is `Strong` or `Back`, never `Weak`.
Test: `the_plain_class_is_not_equivalent`. **Consequence:** M1a takes the adaptive class only.

## 2. The source is a field: a handle without a lease

`y.g = x.f`, where `x.f: ArenaRef` points into the arena of `x` itself. Such a handle is `Arena`: it holds no lease, and its clone holds none either.

| | today | without the rehome |
|---|---|---|
| rehome | `t2` takes a lease for the owner `y` | - |
| end | the drop of `t2` is an E1 event: the target becomes a candidate, **a generation starts** | nothing is released, **no event** |

No garbage is lost. The target only gained a lease, so coverage holds without the event.
But the next garbage used to join the generation that had already started. Without it a generation of its own starts later, and so it is collected later. At K = 5, WORK = 1000: after 5 safepoints instead of 4.
That comes from the progress trigger and not from the pressure, so the difference accepted for WORK (D2) does not cover it. A named local can carry such a handle too, if it was filled from a field.
Test: `a_handle_without_a_lease_would_start_its_generation_later`, at 1/0, 5/0, 1/1000 and 5/1000. **Consequence:** the source has to be a local whose every definition classifies for a lexical arena.

## 3. WORK = 0 means: at the next safepoint, whatever K is

The plan first said that with WORK = 0 a larger K delays a collection. **That was wrong.**

`collector.rs:959` decides with `let pressure = work >= runtime.config.work_threshold;`. With a threshold of 0 this is always true, so a poll that finds a pending generation collects it at once. The age of the generation is computed too, but it can only add a reason, not take one away.

| WORK | K | a pending generation is taken |
|---|---|---|
| 0 | any | at the next safepoint |
| > 0 | K | when the work reaches WORK, or after K counted safepoints, whichever is first |

- So 1/0 and 5/0 give the same collections. `a_handle_without_a_lease_would_start_its_generation_later` asserts that in both garbage goes at the first safepoint.
- `conversions_without_the_rehome_collect_the_same` compares the two sequences at 5/0 too, and with K alone, the threshold being one that is never reached (6 and 2^40).
- For the calibration in #503: K has to be varied together with a WORK above 0. A row with WORK = 0 is one configuration, not several.
