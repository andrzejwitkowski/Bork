# `Vec` vs `SegVec` benchmark (#364)

`tools/bench_segvec.sh BORK [runs]` builds each `tools/bench_segvec/*.bork.in` once per type and reports the median run time
and peak RSS. The runtime has no arena byte counter, so peak RSS stands in for "arena bytes"; it is page granular and
includes the runtime itself. Single machine, 5 runs, no pinning: read differences under about 5% as noise.

| workload | type | seconds | peak RSS (KB) |
|---|---|---|---|
| index_heavy (1M elements read 50 times) | Vec | 3.44 | 6252 |
| index_heavy | SegVec | 3.26 | 5776 |
| push_heavy (4M pushes) | Vec | 0.27 | 18676 |
| push_heavy | SegVec | 0.28 | 17644 |
| two_vectors (2 x 2M pushes in one loop) | Vec | 0.27 | 17940 |
| two_vectors | SegVec | 0.28 | 17884 |

## Reading it

- Within noise on time: indexing through one `ctlz` and one extra load did not show up against `Vec` in these loops.
- No clear memory win in peak RSS. The issue's argument (abandoned buffers, no in-place growth when two vectors interleave)
  predicts a difference, but `Vec` already frees the old buffer on growth (#363), so the arena reuses it, and RSS is too
  coarse to see the remaining fragmentation. A real answer needs a runtime counter of arena bytes in use and wasted.
- What `SegVec` does change today is semantic, not measured here: `push` under a live `&v[i]` is accepted
  (`programs/build/segvec/push_under_view.bork`) and rejected for `Vec`.

Not decided here: whether `SegVec` should become the default (the issue says "measure, decide"). These numbers do not argue for it.
