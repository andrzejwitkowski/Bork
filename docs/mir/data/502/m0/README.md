# #502 M0: what a local liveness proof could save

Research only: no runtime, compiler or RFC change. Both patches are throwaway. Gates and the definition of work W were written first: `GATES.md`.

**Recommendation: PARTIAL CONTINUE.** Take variant A to M1. Reject B0. Do not implement B1 as it stands: it wins 30-400x for a cache in a dynamic holder, but only if no request passes the reference with `move`
(or with a stack rule that has no proof), it fails the write gate at 256/64, does not work for many small caches, is starved by A, and its hot-path cost is not shown to be under 3%. It needs its own design (REWORK).

## 1. What is left after #512

W per request, N=3000, REP=1000, rc. The defaults are 1/0 today.

| request | 1/0 | 256/64 | 4096/16384 (REP=20,000) |
|---|---|---|---|
| never touches the cache | 17 | 14 | - |
| reads a lexical cache; refers to it without a cycle | 20; 3 | 18; 1 | - |
| leaves a dead cycle pointing at a **lexical** cache | 21,022 | 4,684 | 53 |
| reads a cache in a **dynamic** holder | 21,018 | 4,509 | 50 |
| refers to it without a cycle | 21,000 | 2,983 | 23 |
| leaves a dead cycle pointing at it | 42,019 | 4,680 | 80 |

The first two rows were solved earlier. The others grow with N. This confirms the preliminary counts (3, 3 and 6 million members for 1000 requests), with one correction: a *lexical* cache costs
something only if the request also leaves a dead cycle. The preliminary `miss_below=61` is confirmed exactly (`http_read_only_pending`, 256/64): when the last generation of the build is
still pending at the first read, the certificate takes a momentary reference into its baseline, and every later generation is analysed (1,303 W per read; A 1.8x, B1 15x, A+B1 4.5x). At 1/0, or once the generation is settled (`http_read_only`), the reads cost nothing.

**Also left, and helped by no variant:** changing a link between old nodes in every step (`dynamic_vec_phased`): 41,986 W per change at 1/0; A 1.1x, B1 0.9x.

**At 4096/16384 no variant gains anything**, because batching already spreads the cost. That is a matter of the defaults (#503), and it delays reclamation.

## 2. Gains over the base (steady W, rc / rc-hybrid)

| scenario | K/W | A | B0 | B1 | A+B1 | perfect knowledge |
|---|---|---|---|---|---|---|
| cycle, lexical | 1/0 | **876 / 934** | 0.9 | 0.9 | 876 / 934 | 914 / 955 |
| | 256/64 | **212 / 109** | 0.9 | 0.9 | 212 / 109 | 222 / 111 |
| read, dynamic | 1/0 | 0.9 | 253 / 252 | **253 / 252** | 253 / 252 | 1051 / 711 |
| | 256/64 | 0.9 | 19 / 32 | **43 / 32** | 43 / 32 | 257 / 107 |
| reference, dynamic | 1/0 | 0.9 | 313 / 373 | **308 / 370** | 308 / 370 | 7000 / 12367 |
| | 256/64 | 1.9 / 1.6 | 46 / 36 | **46 / 36** | 19 / 12 | 2628 / 3102 |
| cycle, dynamic | 1/0 | 1.7 / 1.8 | 371 / 418 | **368 / 416** | 471 / 483 | 1827 / 1345 |
| | 256/64 | 1.9 / 1.6 | 43 / **1.0** | **42 / 32** | 26 / 17 | 222 / 103 |
| the same, a write every 100 requests | 1/0 | 1.7 / 1.8 | 31 / 37 | **31 / 37** | 32 / 38 | 1758 / 1314 |
| | 256/64 | 1.1 | 1.5 / 0.9 | **3.5 / 2.8 (fails 10x)** | 3.5 / 2.8 | 214 / 102 |
| the same, reference passed with `move` | 1/0 | 0.9 | 0.9 | **0.9; 368 / 416 with the stack rule** | same | 2101 / 1422 |

All programs: `tables.md`. 0.9 means the checks cost 5-15% more W and find nothing.

- **A passes its gate** in all four cells. It does nothing for reads of a dynamic cache, whose nodes have no root of their own.
- **B0 fails.** The prefix takes in whatever exists when it is issued: with 256/64 an in-flight request got into it, as a root or a member, and its end voided the only certificate
  (`cycle_dynamic` rc-hybrid, `write_dynamic`, `root_loss`). And 200 older arenas with a root (`decoys`) prevent it entirely.
- **B1 passes for reading and referring, and for writes at 1/0. It fails for writes every 100 requests at 256/64**: 100 requests trigger only about 22 analyses there, and each new certificate first waits for two and then costs 1.7.
- Writes every 10 requests: 3.3x at 1/0, 0.8-0.9 at 256/64. Every request: 0.9-1.1, up to 20% more W at 256/64.
- A list that hangs from its head only and is cut half way (`chain_cut`): B1 9 / 8 at 1/0, 3.0 / 1.8 at 256/64.
- A and B1 solve different cases. Neither replaces the other.
- **A starves B1.** Smaller analyses earn less of the credit that pays for a certificate. At 256/64 `root_loss` falls from 14 / 12 (B1) to 1.8 / 1.6 (A+B1: 5-6 attempts, none succeeds), and a reference to a dynamic cache from 46 / 36 to 19 / 12, about 10 / 7.5 times
  A alone, so the gate against A is missed for rc-hybrid. A would ship first, so this trigger has to be redesigned. Not tuned here.

**Scaling.** After the certificate a request costs 21 (read), 27 (cycle), 6 (reference) and, with A, 24 (lexical cycle) at both N=1000 and N=10,000 (at 1/0 only; `marg.txt.gz`, difference between REP=100 and 200).

## 3. Cost of certificates (B1, N=3000)

- *Issuing*: 35,206 units, 1.7 analyses of the cache, including one pass over D to find the oldest root. Before it, two analyses are wasted on purpose. Longest attempt 0.24-0.9 ms; 1.0 ms at N=10,000, where an analysis takes 0.9.
- *Where a proof can come from.* The analysis that just ran cannot supply it: it follows edges forward and never meets the holder. In `read_dynamic` at 1/0 no analysis contained an arena with a root. A pass from **all** roots was not run: it must read all of D like a `Full`, and would
  give one group per root. A bounded pass from one old root is the only one that worked.
- *When.* Issued after the garbage of the request is gone. Taking the first root in the order of D hung the certificate from a request's reference (69 failed uses in 80 requests; an earlier prototype and version of `chain_cut`, rows not kept); the smallest `ArenaId` fixed that. It is a heuristic.
- *Checking*: one lookup of the root per group and safepoint, one byte per arena.
- *Invalidation*: O(1). In the programs only `move` of a local reference had no known owner. Dropping a local does not, contrary to what #512 suggested: a lexical arena drops it and is known not to be in D.
- *Failed attempts* back off by powers of two. *Id limit*: with 2 ids for 6 caches the fallback works, 22-24 attempts refused, same garbage under the oracle. Reaching 255 for real did not happen (next point).
- **Many small caches do not work** (100, 255 and 300 caches of 60 nodes: 0.8-0.9). Looking for a root passes over all of D and costs more than analysing one small group. An affordable way to find the root is open.

## 4. Time, pauses, memory

Shared desktop, one process at a time, 5-11 alternating rounds: indicative, not acceptance (`times.txt`). Whole program with the build of the cache, rc 1/0, N=3000.

| program | base ms | A | B1 | pause p50 / p99 / max, base -> variant (us) |
|---|---|---|---|---|
| cycle, lexical | 241 | 20 | 272 | 221 / 490 / 968 -> 1.9 / 2.9 / 1454 (A) |
| read, dynamic | 238 | 259 | 23 | 205 / 243 / 699 -> 0.6 / 2.8 / 1092 (B1) |
| cycle, dynamic | 468 | 293 | 20 | 221 / 246 / 1946 -> 0.9 / 3.5 / 1427 (B1) |
| write every 100 | 480 | 268 | 38 | 223 / 482 / 700 -> 0.9 / 523 / 1066 (B1) |
| cycle, dynamic, N=10,000 | 563 | - | 68 | 874 / 1136 / 2479 -> 0.9 / 897 / 2460 (B1) |

An attempt runs inside the pause of the analysis that triggers it and is counted there. The worst pause is therefore an analysis plus an attempt, about 2-3 analyses, and grows with the group; none came near 50 ms here. Generations settled without an analysis are in
no pause histogram, so the percentiles of base and variant cover different populations. Without a cap the attempt on a very large group is as long as a `Full` of it.

- **Fast path, A alone** (`variant-a.patch`): +0.003% instructions on `op_ref_update`, +0.005% on `adaptive_churn`; time 1.018 and 0.977. No hook, no field. **Where it cannot help, it is above the 3% gate**: 1.049 (`read_dynamic`) and 1.055 (`write_dynamic`
  every request, 256/64), because each new target is looked up twice. Reusing that lookup should remove it, which M2 must show.
- **Fast path, B1**: +1.2% and +2.7% instructions; time 1.048 and 1.159 in the last series, 0.965 for the latter in the first. **The 3% gate is unresolved and at risk.**
- *Memory*: 0 bytes per arena, `ArenaControl` stays 64 (asserted at compile time, release and debug-runtime): the group takes its last padding byte. Certificates: projected 6 KiB per domain at 255 groups. An attempt holds a set of the visited arenas; peak RSS at N=10,000 is 9,692 against 9,440 KB.

## 5. Correctness of the experiment

- 792 cells at N=3000 and 100 + 160 + 180 + 60 + 32 others (writes and groups, scales, controls, defaults, read-only) agree with the base in output and in the hash of (poll, sorted ids) over everything destroyed.
- 1172 cells at N=60 under `debug-runtime`: the `Full` oracle checks every garbage set and pruned seed, an audit rebuilds every usable certificate from its root. No failure.
- Mutations caught (`mutations.txt`): invalidation ignored, root not checked, group id reused too early. The first programs did not catch them: their caches never really died. `chain_cut` and `root_cycle` were written for that.
- `variant-a.patch` cuts in every `Incremental` and was only timed. The variant that ran under the oracle is `a` of `experiment.patch`, which cuts only at the tracked poll with no `Full` due.
- The stack rule passes the same runs but has no proof. It assumes that no registry entry of an arena in D points into the stack.

**Sketch for A** (to be proven in M1). Stop at arenas with S > U. (1) No arena on a path from a candidate to garbage is live, so no garbage is hidden behind a stop. (2) All owners of leases on garbage are garbage and are visited, so its residual count is exact.
(3) A visited live arena is reached from a visited root, or a live arena outside the visited set holds it; that lease is not subtracted, so it is marked. Hence the same garbage set, and an empty one still means that D has none, which is what the global certificate (§9.6) needs.
Taking or not taking that certificate after a cut analysis changes the gain little: `chain_cut` rc-hybrid 1/0 2.1 against 1.7, `cycle_dynamic` rc-hybrid 1/0 1.8 against 1.9, the rest is equal.

**rc-hybrid.** A smaller analysis adds less to `spent`, so fewer sampled `Full`s run. They are not needed for correctness, but M1 has to state it.

**Paths that remove an edge, as hooked for B1** (the full audit belongs to M1): `store` over a counted handle (owner known); `run_drops` of `RefSlot`, `BufRefs`, `StrongRoot` (known), including `destroy_set`; `bork_ref_drop`, `bork_ref_move*`, `Enum` glue (unknown: invalidates);
opaque callbacks of owners outside D (invalidate all). E2 and lost roots need no hook, because S > U of the root is read at every use. `BufGrow` moves handles within one owner.

**Controls** (whole program, `controls.md`): chain, churn, scc, op_ref_update, repeat_decrement and small_dead_cycle do exactly the work of the base. `adaptive_fanout` 1.08-1.09 for A and B1; `dynamic_vec_phased` A 0.87-1.01, B1 1.09-1.24.

## 6. Relation to #395

A static filter can remove analyses of types that cannot form cycles. The cached nodes here can, so it would not remove these costs.

## 7. NOT_RUN

- N=100,000: BLOCKED. 6,009-6,102 MiB were available, the plan requires 6 GiB. One million arenas: not attempted, same reason.
- `tracing` and `Off` as controls; very wide nodes and `Enum` containers; requests per second; reclamation latency in ns (the safepoint of every destruction is identical).
- 21-pair A/B, smoke, accept, calibration (#503). Formal acceptance: NOT_RUN.

## 8. Reproduce

Base de6f979, tree 93acd9e, CI green. Apply `experiment.patch` (or `variant-a.patch`) to a copy of `crates/bork_runtime`; `lib.sh`, `build.sh`, `run.sh`, `matrix.sh`, `sum.py -p`, `time.py` with `M` = work directory and `BORK` = compiler. Programs: `gen.py` writes
`tools/bench_adaptive/extra/http_*.bork.in`; the manifest of the matrix is unchanged. Raw rows: `*.txt.gz`. Hashes, host and toolchain: `MANIFEST.txt`.
