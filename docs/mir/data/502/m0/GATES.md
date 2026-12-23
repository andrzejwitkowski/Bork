# #502 M0: gates and definitions, written before any measurement of a variant

Base: de6f979 (tree 93acd9e). Primary cell: N=3000, REP=1000, policies `rc` and `rc-hybrid`, K/WORK 1/0 and 256/64, small allocator.

**Phases.** build = up to marker 1001; steady = 1001..1002 (the requests); teardown = after 1002. Gates apply to *steady*; issuing a certificate counts where it happens,
and build + steady is reported next to it.

**Work W** (steady) = analysis (members + edges + registry entries + slots) + pruning (checked seeds + hint units + scanned units) + boundary checks (one per member or target tested)
+ certificate checks + issuing (arenas, entries, slots, edges; failed attempts included) + invalidation tests that reached a certificate + membership writes and clean-up.
`members + edges` is reported separately, because earlier stages used it. Neither is time.

**Gates.**
- A: W at least 10x lower than the base where a request refers to a live cache held by a lexical `Vec`, if the base does substantial work there. Effect on the dynamic cache is reported.
- B0, B1: W at least 10x lower than the base, and than A, for reading and for referring to a cache in a dynamic holder. Same with a cache write every 100 requests.
- Scaling without writes: steady W per request does not depend on N.
- Writes every 10 and every request: reported; no confirmed substantial regression.
- A base that already does small constant work per request is "solved earlier", not a failed gate.

**Choice.** The cheapest variant that passes. If A is enough, B needs a substantial gain of its own.
