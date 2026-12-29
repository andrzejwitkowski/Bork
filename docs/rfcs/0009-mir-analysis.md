# RFC 0009 — MIR analysis architecture

**Status:** accepted for staged implementation, 2026-12-26.  
**Audit baseline:** `main` at `cb680a0`. Rebase every implementation plan on current main.  
**Scope:** MIR analysis, planner, executable verifier and their contracts; no language semantics, ABI, LLVM or runtime changes. RFC 0006, 0007 and 0008 remain normative for memory safety.  
**Provenance:** consolidated from the approved [v4](https://claude.ai/artifact/96vquhppra5MeoyxtZcTJ9#68276e92-b228), [v3](https://claude.ai/artifact/NP2rWGeUpmcB8oA6oYraWw#f6b57633-269f) and [v2](https://claude.ai/artifact/Mj1MEJ8Uf2jLGwVgx3j8Re#ca0a1b1d-731a); v4 supersedes inconsistent earlier decisions. This document is the implementation reference, with those drafts retained as audit evidence. Independent review: GO (9.8/10), conditional on the stage gates below. No actual Bork compiler/tests/corpus were executed by the RFC audit (guard unavailable). Model/extracted-code experiments are evidence, not compiler results or a proof of transfer soundness.

## 1. Motivation and scope

The lease state grew from 21 to 75 fields in 23 days; #482 alone added 38. At the audit baseline 36 fields describe the heap and its different havoc scopes. Four mechanisms recur:
- M1: a fact about a mutable place is mistaken for a fact about a value (#533, #544, #536).
- M2: absent knowledge becomes an absent obligation (#492, #541, #555, and missing MIR facts).
- M3: planner, escape analysis and verifier independently decode the same events (#482, #565).
- M4: each new field fact multiplies the number of havoc scopes and clearing rules.

Keep the neutral/executable MIR boundary, storage.rs, existing slot/lease protocol, SP, Conf, T1, O1, P3 and I5', independent runtime assertions and independently inferred planner/verifier facts. Front-end type/ownership issues require their own work; this RFC is not a general compiler rewrite. The alternative of a single flow-insensitive solver for all safety rules is rejected: SP and T1 depend on order. A central dictionary alone is insufficient because stale shared-place facts would remain representable.

The accepted architecture is a staged shared-cell model with a bounded abstract domain, a checked post-fixpoint, unified heap and symbolic contracts. Group A closes safety holes; group B is mandatory before the next milestones; group C is optional. Do not equate closing #533 with finishing the refactor.

## 2. First independent fix: absorbing provenance (PR 1)

`Pv = Ways(BTreeSet<Alt>) | Many { claims: bool }`. Retain MAX_ALTS=8. Join Ways by union below the limit, otherwise Many with the OR of claims. Many absorbs every later join, including late claims; no synthetic observation pin. A missing map entry is NOT Many: pv_consistent treats absence differently. Preserve the entry. A claim includes a poisoned alternative or dynamic arena. Many grants no proof of SP, dynamic owner or current-instance identity; claims_unproven remains conservative.

Mandatory transfer rules:
| Operation | Many input |
|---|---|
| cap / join_pv | absorbing, claims OR |
| copy of same ref (ref_val_pairs, set_ref_pv, clone) | preserve Many and claims; never reconstruct Ways(unproven) |
| both with unknown or empty | preserve Many, OR claims; empty must not erase the fact |
| derive same value | Many, OR claims including result arena claim |
| derive new value (Bind/CallFresh) | fresh Ways may carry independently justified new evidence; if input Many claims=true and result in dynamic n, use Root::Old(None) |
| Vec copy | preserve relevant poison=claims |
| Observe | independently new pin, pairs=None, poison=claims |
| field read with proven fo | new evidence comes from field, not stale holder |
| aging / unpin / region end / new root | Many unchanged |

Check all ~35 Pv uses. Extracted v4 experiment: 407 v3 copies lost the flag and absorbing state; initial PR1 candidate was looser in 7/4M states due to an old-instance rule; adding the rule gave zero looser states in that sample. This is not a proof. Directed tests: 9 dynamic alternatives, 9 static, late claims, clone, both empty/unknown, old instance. Test ACI join, ceilings, differential transfer old vs new, old no-termination CFG (section 11), current real fixpoint and attempt a source reproducer. STOP if a new acceptance or corpus rejection occurs; do not broaden semantics to achieve green. PR1 does not promise monotonic transfer or schedule-independent verdicts.

PR2 (retain individual paths in ordinary ref_val_pairs rather than merging) is **optional C**. It is not part of PR1 except for preserving Many. V4 corrected v3: random order differences remain with all transfers (1,267/20,000 after PR2); derive with known arena remains nonmonotone. PR2 was looser in 335/4M modeled states, even before widening in 5. Separate change list and inspect before enabling. No claim of full order independence. If a real verdict depends on schedule, investigate safety immediately; absence of monotonicity alone does not establish unsoundness.

## 3. E1: semantic MIR events

A single exhaustive syntax-level dictionary describes memory events, not aliasing or safety conclusions. Event variants: Read(place), Consume(place), Write(place, source, kind), Expose(place, closure, index), Arena(create/reset/end/root), Lease(Link/Unlink/Move/Register), Observe(take/register/release), Invoke(callee, args, hidden arena targets), Nothing(reason). Link/Unlink are semantic events, not instructions to increment/decrement or traverse the collector. Full Place projections; no guessed aliases. A call describes its operands, not the effects of callee bodies. Consume every move including arguments/captures. Read and consume old operands before write; Store links new value before unlinking old then writes; Reset ends old and creates new instance. ByAddress exposes the slot; Borrow copies the handle, not the address of the source variable (verify in lowering). Buffer cell access is not exposing a local.

Destructure MIR enums and fields exhaustively without wildcard or `..`; consumers dealing with memory exhaustively classify each event. Enforcement via targeted lint or source test in CI. Explicit Nothing has reason and golden. Required: old walk/Use projection equality on corpus; per-variant golden event sequences; independent small interpreter logging concrete accesses without importing event dictionary; mutate events (including missing/wrong place/order and empty events). Exhaustiveness alone does not prove completeness. Planner and verifier share only syntax/semantics, not alias answers, conclusions or proofs. Zero verdict changes in E1.

## 4. E2a: checked solution (before cells)

Separate Working, Solution and Frozen. Working owns block entry states X, cells C (initially none), reader/flow dependency maps and queue. Reads register dependencies before returning; raises join monotonically and enqueue readers (including self); cell edges propagate increases. Solution immutable. Frozen has no queue, no ability to repair results. Diagnostics and summaries only from certified output (type/API boundary), each reachable block visited once for diagnostics; one final Conf check per cell, deterministic witness. Separate B/C runs, no leaking cells across analyses.

Frozen replays all reachable transfers on final inputs and the frozen contracts K; it does not trust solver visitation/dependency lists. Every C1–C6 condition is required:
- C1: initial state <= X(entry).
- C2: for each reachable block and successor, transfer output <= X(successor); successor marked reachable.
- C3: every re-evaluated raise(v,w) satisfies w <= C(v).
- C4: recompute cell-to-cell edges from syntax/semantics independently of scheduling; for a→b, C(a) <= C(b).
- C5: every contract read uses current frozen K, and each recomputed property is <= its frozen contract; compare all properties, not just Writes. Missing proof is Unknown, never cached permission.
- C6: run SP, Conf, T1, outlives and cell checks from certified X,C, never stale diagnostics. No codegen if certificate fails.

Three different claims: finite ascending joins + finite domain + finite scheduling establish termination; C1–C5 establish a post-fixpoint (not necessarily least); local abstract transfer soundness relative to concrete execution establishes safety by induction, then C6 checks obligations. C1–C6 do NOT establish local transfer soundness. A wrong transfer may fool both; independent event oracle, adversarial edited MIR, runtime differential execution and mutations are required. Mutate dropped/reordered queue, skipped successor, missing CFG join, missed readers, missed cell edges and stale contracts; detected failure, no emitted executable. Test randomized FIFO/LIFO schedules; differences must be investigated, not papered over. E2a is behavior-preserving except fail-closed on invalid certificates; zero unexplained differences.

## 5. E2b: shared cells, Value and Hold/Reach model (#533)

### 5.1 Places and two directions

Three classes: private (no address); only creator writes (address exists, all relevant contracts prove Never); shared (any closure may write, including Unknown). A closure's Holds carries snapshots for by-value captures and addresses (CellId) for by-address captures. InPlace has its own environment cell for values across calls. Only creator writes: use current private state at call, never snapshot at creation. Shared: use the cell after opening. By-value snapshot only ages; never gains later writes. Nested closures and callback captures propagate reachability transitively via direct edges, visited set, not flattened transitive sets.

`CaptureWrite = Never | Stores { value, home } | Unknown`. Stores(NIL) is a write; Unknown and missing contract are not Never. Unknown means conservative Any and lost home. A verified-only-writer classification needs proof for all aliases/nested closures. Borrow is not Expose. Establish all address-exposure routes in E0.

One CellId per variable; C lives outside the flow state. **Start with open-on-exposure, never close (variant B)**; not global from function entry and not v2's unsafe lifetime closure. At opening, seed C with the current value; replay literal Writes using snapshots/terms, add edges for by-address sources. open is monotone per path. Private writes strong; open shared writes join the cell; only-creator writes keep private flow fact. A join of open and closed paths must also raise C with closed-path value. Reprocess readers on growth. A shared read loses age/identity/protection evidence, not obligations. Reads/copies must never accidentally resurrect stale facts. End-of-body cell Conf includes all reachable writes, also ones never read or calls never executed. Fallback if E0 rejects this architecture and revision 3 passed every required gate of E0 itself: implement #533 revision 3 with its full acceptance/mutation list and independently cover reverse direction before continuing; no silent narrowing of scope.

Reach at a point uses snapshot + current creator-only locs + shared cells + InPlace env; read each shared dependency through CellAccess. Reach<'s> is a private small module, no Clone, public fields or conversion to storable Value; query methods (fits/may_name) instead of reusable snapshots. Borrowing and module privacy protect against accidental staleness, not deliberate misuse. Do not store point-specific answer across mutations.

### 5.2 Abstract domain

Use product Value: target obligation Within (Anywhere, one required region, Conflict), names_scoped for I5'/leaving-body, Carrier (separate Within and open), Rest (Nothing <= NotScoped <= Any), known Few<(Own, Epoch)> (set <=8 or absorbing Many), object sites and Holds. Distinguish Unassigned (neutral only with independent definite assignment check), NIL (assigned None), Unknown (top knowledge, not no duties). A total lookup must use the correct meaning for its domain; missing heap or contract knowledge is Unknown. Within joins related regions to deeper, unrelated to Conflict; start with one region, not four (v4). Scope of obligation depends on parent region, not current generation; age belongs to positive evidence (Weak/Arena exception, Root::By). Few widening cannot remove Within, carrier or names_scoped; normalize Many so Rest >= NotScoped, with scoped obligations retained. A value's NotScoped can survive in a cell with all writes accounted for; heap write/unknown writer must not promise it. Unknown closure/call sources expand conservatively. Do not conflate `Pv::Many` with `Few::Many`.

Mandatory safety table:
| Fact | Treatment |
|---|---|
| target Lex/scoped region | preserve as Within even under havoc/widen |
| explicit scoped target | preserve names_scoped |
| carrier | separate obligation for outlives/T1, set on Store/Rehome, unknown is open |
| ref_old, Weak/Arena exception, Pv/Root::By | shared reads may lose proof, never obligations; mark possible old instance |
| pts / oid / field identity / pins | sites union + untracked; drop identity/pin for replaced value, not observation snapshot |
| live, registered/all, pending, obs, cleanup | slot/observation protocol stays separate |
| adaptation | check union of reachable adap_open for Any, not order-dependent |

Check obligations at every new holder (assignment/clone/field/capture/call/return/observation/end). Cell region must fit Within and for Any potential scoped parents; no exception without current-instance proof. Literal must check registration on every path for each writable reference slot in creator arena (callee parameter Store alone does not). Observation is snapshot/pin of observed object; rebind does not invalidate independent observation. Preserve all old safety rules.

### 5.3 HomeProof

Do not assume home is preserved for object rebind. Home(h) captured at exposure is a0. For every closure Store require placed and Own::Param(h) (including nested writers); for every creator Store while open require same current-instance a0. Only both justify Kept. Unknown/Lost: discard home facts f, placed, pv / owner evidence during open; use conservative checks, not optimistic aliasing. Always discard object identity, field snapshots and old pin evidence for replacement; old aliases retain their own facts. Test Home(h) vs ObjectArena(h), move other arena, factory returning in sink, reset, safepoint and nested captures. E0 must verify builder's actual Home lowering on mandatory accepted #533 corpus. Do not assume syntax-shaped proof.

### 5.4 Contracts and topology boundary

Symbolic Term = Arg(i), ReachOf(i), ResultOf(i), Fresh, Any; bounded depth; unsupported becomes Any. No RegionId/local/arena IDs from callee cross bodies. Calls/keeps compose through callees, callback reach substituted at invocation. Partial unknowns independent by property. Phase B computes Writes without other Writes assumptions (INV-7); phase C recomputes from scratch with frozen contracts, rechecks all computed Writes <= frozen. Keep topology questions behind one read-only view (region tree, scope parents, older/current instance); never_expires(slot) and may_be_back(slot) are separate questions (semantics vs representation). No future optimization yet.

## 6. E2d: environment lifetime (mandatory); E2c closing (optional)

A callable handle copy is not necessarily a copied environment: copy_closure_into may return the same pointer without copy function. Environment with ByAddress must not be used beyond its arena; source typechecker is not sufficient. Facts travel through local, field, buffer, cell, nested capture, CopyInto, return, call, promote and aliases. Use Envs { known: set<ArenaKey>, rest: EnvRest } where Nothing < Foreign < Unknown. Foreign may additionally name caller environments, never an arena of this body; Unknown includes local leaked_envs and foreign. Missing callable entry = Unknown, separate from Unassigned. N12: every live local environment is either in known for the value or in leaked_envs. Leak set only grows.

| Event | Rule |
|---|---|
| untracked field/container write | add transitive known envs to leaked_envs |
| untracked read | Unknown |
| tracked write / havoc | join; retain known under havoc, increase rest |
| unknown call | leak reachable argument envs (incl fields); result Unknown |
| proven keeps={} but missing result | preserve known from arguments, rest >= Foreign and Unknown if argument Unknown |
| result known but keeps missing | leak args, use result proof |
| CFG join | union leaked_envs/known, max rest, missing callable entry Unknown |
| closure parameter entry | Foreign |

Independent rejection of dead environment on executable MIR, including malformed plans and no subsequent read in producer. Unknown keeps means may retain; if legitimate corpus is rejected, STOP and prove missing keeps rather than weaken obligation. Do not defer E2d until E2c. Model v4: 200k cases; v3 literal unknown-as-empty yielded 537 underestimates, 96 accepted scoped violations, 85 accepted dead envs despite E2d; v4 Unknown+leak had zero in all three categories. This model omits buffers, SP/T1 and full language. Earlier v3 245 number was underestimates, only 37 actual scoped violations.

Optional E2c only after E2d: may_close(alpha) if known end and no live local/field/buffer/cell names alpha and alpha not leaked; otherwise leave open till body end. On closing last env, restore aged C as flow fact; no close for ResultSink/mixed ByAddress+InPlace or unresolved aliases. Merge paths conservatively, reset ends prior instance. Mutate every leakage route and query; missing proof must leave open. One cell per variable; period-keyed cells/reach caching only with measured need. Closing is not needed for safety; E2d is.

## 7. E3 planner correction (#565) and baseline builder bugs

Do E3 early (approved v4 reverses old D2 in #533), independently of lease.rs. In analyse_caps handle RefOp::Store; contract Rebind(param, origin) transfers captured write at closure creation (possible future invocation) to creator variable, confines by region(capture). Propagate nested closures and indirect writes, promote when source/recipient unknown; no assumptions shared with verifier. Keep neutral MIR. Seven #565 programs must exit [7,3,7,7,7,7,7] and P5 pass; three collector modes, clean debug audit; no unrelated promotions/changes in memory_plan golden. E3 fixes source programs but does not close #533: edited-plan tests remain mandatory. If E3 is not independently safe, stop and sequence after E2b instead. Fix existing #534 (block result sink/rehome) and #552 (Option payload binding needs proper cloned lease) separately before the behavior-preserving migration baseline, not by weakening the verifier. These are existing work, not new duplicates.

**As implemented (PR A of #565).** A closure literal replays its body's facts as a possible later call: `Rebind(captured variable, sources)` for a write of a by-address capture, a `Lease` owned by that variable (`Var`) or by every environment of the body (`Env`), and what the body stored into captured objects. The planner tells apart program-lived nodes that escape from those only the body's own verification needs, and a literal replays escapes only. Unknown provenance is one origin, `OUTSIDE`: program-lived, never a key of a fact about an object, and no proof of an owner; a write through it promotes what is written and taints the field everywhere. Whether a variable may be written is decided from the text (a least fixed point over closure literals), apart from what it may receive. New rules never read an empty set during the fixed point; what is unknown on the settled state is marked open and judged again. No change to the verifier. P5 was refuted by E0; its shapes stay as tests. Data: `docs/mir/data/565/`.

**As implemented (PR B of #565).** The environment of a closure written into a captured variable is made in that variable's `home`. This needs a change in LLVM lowering, which the scope line above excludes: a captureless closure is a constant with no arena of its own, so a variable's home cannot be read from the value it holds, and the environment has to carry it. The call ABI and the runtime are unchanged. The verifier refuses `home(l)` for a variable the body did not capture by address or into its environment, and an environment with captures put into such a variable, or into a field of an object allocated in its `home`, from anywhere else (the object's own arena is as good for its field). It follows whole-value copies and moves forward through one body, with the union where paths meet (the builder makes a literal in a temporary first). A value moved over from another captured variable is judged by what the variable holds when the body returns. Since #583 the builder copies the environment on a `move` whose destination may outlive the source (`CopyInto`), so `a = { k }; b = move a` runs. The rule follows such a copy with what codegen knows about the literal: an environment without `ByAddress` captures has copy glue and moves to the arena the instruction names, one with them stays, and for a source without a literal in the body the instruction's arena is only an obligation, never a proof. A move into an object, and a returned value, are unchanged. The object-lifetime check of the front end judges the home of a captured variable as the region of its local, as before the builder named it. Aliases through fields, results, parameters and containers, and how long an environment lives once it leaves the body, stay with E2d.

This rule (`EnvHomes` in `mir/verify.rs`) is transitional and of limited scope. The requirement on a program is that an environment outlives every use through the variable it was put into; "it is in that variable's `home`" is today's placement policy, which is sufficient and stricter. E2d takes the question over, checks the lifetime relation and not the identity of the arena, keeps the tests and mutations of this rule effective (the `Glue` state of its entries, added by #583, included), and removes it once its own guarantees are at least as strong. The two must not stay side by side as sources of truth.

**As implemented (PR A of #591).** A baseline builder bug of the same family, in blocks instead of closures. A handle read from a field may hold no lease (`Arena`, `Borrow`), and an `if` or a `when` handed it out of the block whose object it came from. The builder now makes one handle for the region the outermost block stands in, right before the value goes into the result and after `?:` has picked its side; it does so unless the object is from before the block or a literal built outside it (what a literal holds may be elsewhere). The verifier refuses a body in which that is missing, on evidence of its own: for every reference and object it records whose end may end it (`mir/lease/ends.rs`: an arena, the end owners of the root chain, the observation the object was read under). These facts are obligations and never a proof of an owner, a target or a protection; a join is their union, a path without a fact adds the unknown one, and an observation that ended does not come back when its slot is taken again. After it, a handle can still be copied, compared and dropped, but every use that goes on to its target is refused, by one check over the existing MIR walker (`looks_at_target`), which the events of E1 replace. A call result keeps the obligations in its lease, and a returned handle may not depend on the function. E4 takes them over with these rules. An object read out of a field or a payload counts with its own proven owner, and without one it is taken to live as long as the variable it was reached from, the front end's rule (#578). Conf, T1, SP and I5', the planner, the ABI and the runtime are unchanged. Data: `docs/mir/data/591/`.

**As implemented (PR B of #591).** The value of an `if val` takes the same route, a returned value is made for the result of the function once, a call is handed on for the arena it was given (the object that names it is copied before the call), and the left side of `?:` is made for the region it stands in if the target's arena is certainly younger, read off the `ArenaCreateDynamic` and `Alloc` the builder emitted. A `Strong` `ArenaRef` goes on to a region of the function unchanged (`Rehome` with `keep`, RFC 0008 §5.5). That is a rule for transferring a value: no new state of the solver, no contract of a function, no alias analysis. The events of E1 and the summaries of E2 see one more takeover of a lease. If the topology of the arenas changes, `younger` in `mir/build/leave.rs` is the one place that asks for their order.

**As implemented (#534).** A call and a name of the arm leave a plain `if` or `when` by the same route, if the handle is made for a place that is certainly not younger than the region around the block (`stays` in `mir/build/leave.rs`, which takes the home of a variable to be what `ref_homes` makes it). Elsewhere the MIR is unchanged and the verifier refuses; the list is in `docs/mir/data/534/`. No change to the verifier, no new fact of the builder. A `Rehome` that names `home` of a `val` of an arm, which only an edited MIR has, is still accepted: that is for HomeProof (#533).

**As implemented (#552).** `?:` and `!!` on an `Option<T>` whose `T` is a reference give their result a lease of its own: such an `Option` is matched as a plain enum (as `when` does), the payload is cloned out of its slot into a temporary, and in a block it takes the route of #591, held as the payload of a `when` is. Only the payload is the result, so the `Option` is not built for the caller (`mir/build/sinks.rs`, `note_returned`). A function without a result arena hoists nothing into one, which also fixes `return s!!` and `return s ?: 0` of a scalar. No change to the verifier, the planner, the ABI or the runtime. The `Option` of a `Ref` still gets an arena of its own rooted in the caller's (#548).

**As implemented (#578).** `mir/escape.rs` follows what an object or a result holds, not only what a value is. One flow-insensitive pass over a fixed set of abstract objects (arguments, what they hold, allocation sites, two points per call) serves both the summaries and the judging; facts only grow, and a body is analysed again only when a summary it reads has grown. `Stores` stays the one escape contract of a function and is **transitional**: its ends are `Arg`, `Under` (`ReachOf` of §5.4), `Fresh`/`Local`, into `Arg`, `Under`, `Var`, `Ret`, `InRet`. `Fresh` is provenance only; an object not shown to be allocated in the result sink is also `Local`, and a call nothing is known about is both. `RetOrigin` is not read, and references bring no lexical obligation (`obliges` is the one place that looks at the type). A proof of the sink that nothing anchors yet counts against only once the summaries have settled, in a second drain of the same queue, so they do not depend on the order of bodies. A callee nothing is known about may write below an argument, unless it is a read-only borrow; a closure environment is not entered.

One exception relies on the planner: where a construct written right into `return` stores the result of a direct call, what that callee put into the result (what it made and what it was passed) is not judged, because `via_call` (`mir/plan.rs`) keeps alive what reaches a returned value through a call. A store this body makes into the result is judged. It is not a general guarantee of the planner. #578 neither changes nor proves that a local of a callee survives `return mk(n)`.

Depths have one source (`Judge::of`). What stays beside the facts, and who removes it: `own`, the objects a local is known to be, for the rules kept from before #578 (callables: #573 / E2d; a callback's arguments and environment: #575; the loop rule of `return`: E1 of #572); the decoding of statements in `flow` and `check` (#572); `Stores` (#575).

Judged as before #578, on purpose: a direct store or a pair of a callable (the lifetime of an environment is E2d; a closure that is only held does not count), what a callback nothing is known about is handed (so a local object can be passed to it; a callback that keeps it is refused where the callback is made, #589), and the initialisation of a new object that is neither returned nor assigned to a `var` or a capture by address (judged where the object is stored). A copy the builder made (`CopyInto`) is judged by what it holds.

Precision given up for now, to be judged again by #571 / #575: the result of an unknown call stored into a holder older than the region of the call; `h.b = f()` where `f` does `return mk(n)` with a local `n`; a local passed through a call into a construct that is returned but not written right into `return`. Fields are not told apart: `val w = Pair(top, n); h.n = w.a` is refused (#574). Each has a case in `tests/mir_escape.rs`. #572 takes over the decoding of statements, #575 takes over `Stores` with the same verdicts on these tests and removes it.

**As implemented (#589).** What a closure holds once it outlives the body is refused unless it can be shown safe; nothing new is proven. No change to the planner, the verifier, the runtime, the ABI or the lowering. In `mir/escape.rs`:

- *Contents.* A value that reaches a captured variable the body writes through, by a store or by the writer's pair at its creator, may hold only environments of closure literals whose captures a copy duplicates: scalars, text, references, arrays and `Vec`s of those, and literals that capture only such. A closure returned by a call or read from a buffer is unknown, not empty. The builder copies a `Vec` moved into such an environment.
- *Fields.* A stored callable is judged against whatever may own the field, also a parameter or a capture.
- *Callbacks.* `Dst::Kept`, as `(Arg j, Kept)` for a callable parameter only: `j` may outlive the call or be called with an object this body made. Every use read off `StmtKind::walk` and `TermKind::walk` counts, except calling it, aliasing it into a plain local, and passing it to a direct call whose summary has no `Kept` there. It is absent from a listed body's settled summary only if neither happens; a body with no summary counts as `Kept`. A literal that keeps an argument may only be called, or passed to a call without `Kept`.

`Kept` and the callback rule are #575's; the contents and field rules are E2d's (#573); `leaves` is replaced by the events of #572. Each takes the fixtures of `tests/fixtures/closure_env_refused` with it, where the programs refused although they ran clean are marked.

Not covered: a closure pushed into a captured `Vec` is no store into a variable, and what it holds behind a field is not checked.

**As implemented (#604, PR A).** An object keeps what is built into it. The builder roots the arena of an object that goes straight into a field of another one, built by a constructor or a call, also through a branch, `?:`, `!!`, `Some` or a field read, in the arena of that other object, not in the result sink or in the block (`note_held`, `holder_sink` in `mir/build/`). What is only read on the way keeps its own sink. The planner, its input (the neutral build), the ABI, the runtime and the lowering are unchanged.

The lease verifier asks for part of this on the executable MIR, without the plan or `RetOrigin` (`content_kept` in `mir/lease.rs`). Where the holder and the stored object both have a proven current arena: a holder in a free dynamic arena keeps free content that is newer than it in its own arena or in one that strong roots lead to from it, and no holder outlives a scoped content arena. It adds findings and no state.

*What the verifier does not see* (the builder is right there, a wrong plan would pass): the result of a call or a closure put into a field, also after `!!` or `?:` (#575, contracts of call results); a value whose owner a join of branches loses, and an earlier or unproven instance of either arena (#533); free content under a holder that is in a region, a scoped arena or a caller's arena (#574). `tests/object_contents.rs` and `mir::lease::tests` record these as accepted today. *Not fixed* (PR B of #604): an object made after what it holds.

*Ledger.* Transitional: `content_kept` and `rooted_under`. Scope: a store of an object handle into a field or a payload. Facts used: `ident`, the owner facts, `older`, `rooted`. Target: the field write event (#572) and the relation of an object to its contents in the unified heap (#574). Removed when #574 refuses the same edited MIR. `note_held` stays.

## 8. B1: unified heap (E4)

Replace all 36 field/poison facts, with Heap.cells keyed by (Site, field), HeapCell containing value/objs/holds, separate must-owner map and indexed Havoc. Preserve key identity (ClassKey etc). Single total read applies every relevant havoc, preserving obligations. Direct indexed range queries; no linear event history. Mirror exact scope and stickiness first, using shadow equality at reads + final verdicts, then remove old state in separate PR. Do not mix precision improvements into mechanical migration.

| Current family | Old fields | Destination |
|---|---|---|
| per field (10) | fcaps, fcaps_opaque, fcaps_param_opaque, fobjs, flocal_env, frefs, frefs_poison, fo, fo_old, fo_poison | cells / owner |
| per site (5) | fcaps_poison_sites, fcaps_opaque_sites, frefs_poison_sites, fobjs_poison_sites, flocal_env_sites | by_site |
| per class field (5) | fcaps_poison_fields, fcaps_opaque_fields, fcaps_param_opaque_fields, fobjs_poison_fields, frefs_poison_fields | by_field |
| all (7) | fcaps_poison_all, fcaps_opaque_all, fcaps_param_opaque_all, fobjs_poison_all, frefs_poison_all, flocal_env_all, fo_poison_all | everything |
| per closure (7) | fcaps_poison_closure, fcaps_opaque_closure, fcaps_closure_extra, fobjs_poison_closure, frefs_poison_closure, flocal_env_closure, fo_poison_closure | by_closure |
| unknown alias (2) | frefs_untracked_fields, frefs_untracked_all | by_untracked_field / all |

Mark carries components lost and may_hold Value; explicit scopes (escaped sites vs all vs untracked etc). Owner strong write after global poison is exception by presence; new targeted havoc removes matching owner entries. Join owner only if same on both paths; marks union. Other fields remain sticky as today; do not introduce general strong overwrite exception. 36 targeted tests/mutations, all old/new reads equal including absence, alias/havoc and closure cases; no verdict changes. Bound number of indexed lookups per read, originally proposed <=6; account for actual closure/scopes explicitly rather than hiding work. Answer where a lease can still be held, even after unknown call. STOP unexplained differential, after two failed migration PRs reassess rather than operate dual heap indefinitely.

## 9. B2/B3: claims, dependency journal and one record per local

B2: Contract per FnSym with independent Claim properties (result, holds, fields, buffers, writes, adapts, calls, keeps, in_sink, fresh and contained_fields as applicable). Unknown weakest on each property. Record every read including Unknown with value/digest in Run for the whole body. Reuse iff all observed property values identical; otherwise re-run full body; no manual can_reuse list. SCC mixed cycles: jointly assume candidate pairs (fn,property) for safety properties only, verify all, downgrade failed pairs to Unknown, recompute affected bodies (full SCC recomputation acceptable); after two rounds remaining candidates Unknown and final reverify with frozen set. No liveness/termination assumptions. Proof first violating step would contradict body verification under true preceding assumptions, conditional on local soundness. contained_fields remains global transaction; no partial stale facts. Test rollback mixed property cycles, unknown-to-proven and proven-to-unknown, compare recompute with fresh solve; certify C5. B2 is behavior-preserving; optional selective recomputation is C.

B3: LocalFact is a **product**, not a tagged sum (a callable may have Pv).
- home = f, placed; guard = Pv; value = refs, ref_old, carrier;
- holds = caps, caps_opaque, caps_param_opaque, local_env, closure_targets, closure_targets_incomplete, closure_may_write (using Envs and symbolic cells);
- identity = pts, oid, fv, fv_old.
Redefinition replaces complete record. Preserve bufs/storage.rs, protocol (live/obs/flag/registered/all/cleanup/stale_reg/pending/fresh/inited/building/esc/stale), arena rooted/created/older/maybe, body adap_open/alloc_seen/repeated/escaped_sites separately. Shadow compare every old/new field and verdict, then remove former maps. No target field count requirement; Rc only if measured profiling shows benefit (C). Exhaustive redefine/end_region/renew_arena and havoc rules; no accidental reset of slot protocol.

## 10. F1/B4: independently verify Fresh

Planner RetOrigin::Fresh is a claim, not evidence. F1 early measures/verifies discrepancies; if real hole (including P7) downgrade to Unknown immediately or reject invalid plan. A transitional Trusted with issue and concrete reason is allowed ONLY for unproven precision, never a known safety hole; count each use. B4 F2-F4 resolves every discrepancy with proof or conservative Unknown; establish each return lies in Sink, placed and body allocation site, reachable fields likewise local or proven Fresh callee; no untracked/poisoned part; ensure no argument retained (include writes/callbacks). Mixed SCC proofs use section 9. Reject falsely claimed Fresh, no permission from planner. Remove Trusted variant with count zero. Corpus acceptance is not evidence justifying trust. F1 can be separated from B4; version F1 measurements may require targeted shadow checks before B2.

**As implemented (#571, F1).** The verifier does not honour `RetOrigin::Fresh`. One place decides, `fresh_proven` in `mir/lease.rs`, and it answers no, so a call with the claim is judged like one of `Unknown` origin: no argument's provenance is skipped (`CallFresh`) and the result is not `placed`. The planner, the builder, the MIR field, the `CallFresh` transfer, codegen and the runtime are as before, and there is no `Trusted`. Measured on `ffd9e7d6`: the planner already says `Unknown` for P7, but a forced `Fresh` was still believed and the program read freed memory. 2254 calls in `programs/` and `tests/` carry the claim (`docs/mir/data/571/`); the ablation of the plan, which ignored all of them, found no new refusal there. The three refusals recorded under #578 come from `mir/escape.rs`, which does not read the claim; they stay with #575.

Precision given up: a call result is judged by all its arguments, also where the callee built it itself. Ten unit tests of the transfer assert this first, and then their original requirements under a test-only switch (`AssumeFreshProven`), which is a synthetic premise and no evidence about the verifier.

*Ledger.* Transitional: `fresh_proven` and the switch. Why: the planner's claim was its own evidence. Scope: whether `Fresh` is honoured, at the two places above. Facts used: none. Target: the `fresh` property of the contract (B2, #575) and its proof from the callee's body (B4 F2-F4, #576). Removed by #576, when the original requirements of the ten tests hold with their premise supplied through `Summaries` instead of the switch, and the P7 regressions in `tests/result_origin.rs` still refuse.

## 11. E0: reproduce and decide, not an infrastructure project

Before production fixes capture baseline on current main with original commit IDs; E0 and PR1 can plan independently, preserve pre-fix reproductions. All P1–P7 are hypotheses except evidence noted; adjust syntax only as needed and record precise concrete behavior. Minimal oracle actual runtime exit/output + debug lease/I5' audit, no full interpreter prerequisite.
- P1 factory-like wrapping: `class Node { id: i32 }; class Inner { n: Node }; class Holder { b: Inner }; fun fill(h: &rw Holder,n: Node){h.b=Inner(move n)}`; main outer Holder(Inner(Node(0))), inner block Node(7), fill(&rw h, move n), read h.b.n.id after block. Expect rejection if object outlives source; hypothesis accepts/freed memory.
- P2 same with `fun mk(n: Node): Inner { return Inner(move n) }` and `h.b=mk(move n)`.
- P3 outer `var out=Box(N(1))`, inner `val n=N(7); val f={ -> out=Box(n) }; f()`, return out.n.id after block. Compare no-closure rejection.
- P4 reverse stale captures: `var r: ArenaRef<N>=N(1); var i=0; val f={ -> i=i+1; if val m=r {m.id} else {0} }; val n=N(7); r=n; println(run(f))`, run invokes FnMut. Check scoped edited plan and real exit.
- P5 same but n and r=n before literal, f only reads r; analyse_caps missing Store hypothesis.
- P6 synthetic actual fixpoint graph: r0,r1,r2 start at distinct dynamic arenas; while c0 { if !c1 { if !c2 {r0=a1}; if !c3 {r1=r0} }; if c4 {while c5 {r0=a2;r1=a3}; if c6 {r1=a4}; r2=r0} else {if c7 {r0=r1} else {r1=a5}} }. The graph has 16 structural nodes and lowers to 25 CFG blocks; use that exact layout, visit limit and test failing on baseline; old code recurred after 886 steps with period 101 in experiment.
- P7 `fun mk(p:N):Box { var out=Box(N(1)); val f={ -> out=Box(p) }; f(); return out }`: inspect false Fresh and deliberately altered plan. 
Confirmed independent P1–P3/P7 safety holes: fix before E2, reuse existing issue if matches, create only confirmed distinct issues. P4 belongs #533, P5 #565, P6 PR1. Record failures as hypotheses/blocked if not runnable.

Bound E0 to <=2 exploratory PRs; prototype on branch, no production merge of experimental variants. Compare revision 3 against open-on-exposure without closing, using #533 seven cases and 20-row list, mandatory accepted, search/flip and run accepted. Differential D1–D7 (unknown h.link with unrelated scoped arena): read before exposure; branch where only other branch exposes; write known after closed block; known read before later unknown writer while open (D4); copy unknown then reassign original; loop and nested closure after block. Reverse direction creator write/closure reads, nested address capture, HomeProof required. Gate: all seven bad edited plans rejected; mandatory accepted stay; reverse holes covered; Home proof shown; zero unsettled; counters within bounds; fewer transfer branches than revision 3. A variant that misses a mandatory case without a local fix is NO-GO. Revision 3 with an explicit reverse fix is the fallback only if it passed every required gate itself. A BLOCKED experiment or two failed variants select nothing, also after two PRs: report what is missing, and decide anew. Production safety fix must not wait for full fuzz infrastructure.

## 12. Tests, scaling and migration gates

Each issue separately planned and reviewed against this RFC, current main and prior review. Each PR either behavior-preserving (zero verdict changes) or deliberate (freeze expected difference list; STOP unexpected). Mutations must fail for each new rule: stale reader, missing closed-branch seed, lost edge, Unknown=Never, Stores(NIL)=Never, omitted carrier/Within/names_scoped on widening/havoc, unchecked writer registration, missing Home obligation either side, old instance, wrong snapshot, stale contract, missing lease/arena event. Existing #482/#492/#530/#541 regression tests retained. Use adversarial edited plan even when planner fix masks verifier hole. For E2d include field, nested, buffer, unknown call, partial keeps and copied handle, no-use paths. For B1 36 old-map mutations; for B2 rollback/test absent fact; B4 false Fresh. Model/oracle, direct unit and actual compiled executions complement one another. Full generator, independent GC-like evaluator, minimizer and nightly CI may evolve separately; minimal independent interpreter for event dictionary remains E1. Run all heavy commands only through scripts/guarded.sh per AGENTS.md; blocked means BLOCKED not pass; no M9 full matrix each PR. CI full suite, local targeted tests.

Scale counter bounds: X shared cells, H height of product domain including sites/places/envs and regions (v3 conservative upper bound 8D+23+S+X+arenas; v4 simpler Within), E cell edges, P cell-reader pairs. Growth <= XH, edge traversals <= EH (E can be X²), additional block visits <= PH, reach O(reachable edges). No fixed cell size claim. Test MIR generated N=100/1000/10000 (last ignored/guarded): independent cells <=2N growth for simple one-write case; chains/cycles; many readers; many calls; no managed captures fast path; heap havoc/reads bounded indexed lookups; no unnecessary flattening. Track cloned facts/allocations, peak memory. Existing cost.rs corpus0, chain4000, self1000; 5% median regression STOP (proposal, same profile and isolated guard); captures benchmark versus revision 3. Do not equate field-count reduction with speed.

## 13. Future milestones (not implemented here)

A: eliminate explicit adaptive implementation choice, starting conservative and proving less tracking; B: arena topology merge/split/reassignment. Distinguish source semantic expiry, physical representation (Arena/Borrow/Strong/Back/Weak), retention, collector graph participation. Counted+graph normal; counted without graph safe for retention but may leak cycles, require proof not on collectible cycle; uncounted+not graph requires retention proof; graph but uncounted forbidden by TE. No ABI/runtime/language change in groups A/B.

Retention elimination rule (v4): D is the whole proposed removal set. For every concrete point at which a removed lease would exist, its target arena current instance must remain reachable by a root path without ANY edge in D, over entire duration. Not just reads of removed slot, and not each edge in isolation. For any reachable arena path, replace prefix ending at last D edge by independent path; suffix has no D. Thus same reachable sets (under model assumptions); preserve all allowed observations including other weak handles into same arena, lifetime and collector semantics. Back edges may allow nondeterministic collection per RFC 0008 §3.5, compare permitted outcomes; counters diagnostic. V4 extracted separate model 1M pairs: read-only per-edge 36 changed results, whole-set read-only 26, per-edge alive 11, whole-set alive 0 among 988,699 accepted; 9,981 safe candidates refused. Not proof for actual runtime. Future RFC must justify the full actual observable semantics and runtime assumptions, update I12 (Ref cannot be Weak today) before lowering, and design new default syntax. No optimization here.

Keep symbolic contracts without body IDs, readonly topology interface, distinct never_expires/may_be_back, semantic Link/Unlink, plan choices not proofs, neutral MIR as input. On plan change rebuild executable MIR and independently reverify all topology facts, fresh proof/contract invalidation. Generic arbitrary merge needs MemoryPlan extension (today nested constructor can share arena, arbitrary distinct Dynamic sites cannot). No incremental solver or optimizer in this RFC. Preserve source expiry behavior; safe memory plan may change language result. Split may create new leases and cannot cut plain owning handles without proof. A after refactor, B practically after A; separate RFCs for both.

## 14. G: final readiness gate (mandatory)

One neutral MIR, four test plans, independent public build/verify API; use existing expired_weak_back_edge.bork shape:
```
class Node { id: i32 parent: ArenaRef<Node> }
class Wrap { node: ArenaRef<Node> }
fun main(): i32 {
    var saved: ArenaRef<Wrap> = None
    {
        val parent = Node(1, None)
        val wrap = Wrap(Node(2,parent))
        saved = wrap
    }
    if val w = saved {
        if val n = w.node {
            if val p = n.parent { return p.id }
        }
    }
    return 0
}
```
T1 all three free and separate; T2 nested Node in Wrap arena, parent free separate: both expected accepted and exit 0. Z1 Wrap scoped in inner block: Conf rejection, no execution. Z2 merge parent into Wrap: memory-safe expected accepted but exit 1, semantic differential MUST flag. T1/T2/Z1 through memory_plan edits, Z2 via executable MIR if current plan cannot express; no new planner feature. Expected legalities are hypotheses to validate early in E0; adjust fixture if wrong with documented equivalent distinction, no weakening G. Build from same neutral MIR, no plan-origin-dependent neutral changes; verify each plan in both orders from scratch, result_origins empty. Compare normalized semantic facts (allocation sites, effects, keeps/calls) equal, topology facts (Node home, Wrap.node owner, roots/older) genuinely different. Separate factory function returning Wrap ensures in_sink/result topology dependency tested; stale T1 facts on T2 must fail C5. Mutants ignore plan, embed body IDs in contract, stale reused reading, global shared state, bypass Conf, compare only verdicts; gate catches each. Runtime off/tracing/rc-hybrid with debug ledger; T1/T2 outputs/expiry agree; Z2 is deterministic in fixture without Back. This gate establishes adaptability, not universal semantic equivalence for all future plans.

## 15. Work breakdown and exit criteria

Suggested implementation sequence (independent E0/PR1/E3 may start in parallel, preserve baseline): E0, PR1, #565 E3, #534, #552, confirmed P1–P3/P7 fix(es) and F1, E1, E2a, #533 E2b, E2d, B1, B2, B3, B4, G. Each separately planned; adjacent related stages may share a tracking issue with distinct PRs/gates. No optional C tasks created proactively. E0 failure invokes fallback described above. No interim unsafe behavior accepted based on later stage.

Done when #533/#565 closed with real reproductions, each P1–P7 resolved or disproved, C1–C6 in every executable verification and green on corpus, all 36 original fields removed, whole local record, Unknown as only absent proof, journal catches actual dependencies, Trusted removed and count zero, G green, no known regression. Related fixed #482/#492/#530/#541 test fixtures remain. #566, #545, #546, #544, #537, #395 get mechanisms, not automatic closure. #540/#542/#543/#544/#546 are verifier safety holes on edited plans: re-run after B1/B2, close only on proof; remaining must be fixed before future auto classification/topology (do not promote speculative optimizations while verifier has known holes). Preserve post-refactor / analyze-post-refactor triage for other existing tasks. #555 front-end independent; check completion separately, no automatic closure. Runtime benchmarking #394/#503 independent. Scope does not close other bugs by assumption.

Group C: PR2 (ordinary copy paths), E2c safe closure, precise split-period/Reach caching, Within up to four regions, Rc local records, incremental/selective reruns, strong field target exception after havoc, unified epochs; only after evidence/need and separate plan.

### Review and evidence note

Final review requires independent post-fixpoint checks (not mere comparisons of solver outputs), actual executable G including unsafe and semantic negative controls, and a single source of architectural truth. This is not claiming implementation or formal soundness. Initial source review was on cb680a0, experiment code was isolated Rust/model (v4 archive `bork-rfc-v4-eksperymenty.zip`); results of real compiler, cost and legal G remain unverified. v4 corrects v3's overstated model statistics and MemoryPlan general merge capability; no numeric estimate is a product guarantee. See prior artifacts for detailed audit tables and raw experimental provenance, #533 rev3 for exact frozen acceptance list, #565 for seven source repros, RFC 0008 for safety definitions. Planner must document any discrepancy with current code and obtain review before changing architecture.
