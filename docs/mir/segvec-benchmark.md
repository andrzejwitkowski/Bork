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
| cache_seq_100mb (25M x i32, 4 sequential passes) | Vec | 8.18 | 133024 |
| cache_seq_100mb | SegVec | 8.21 | 99676 |
| cache_stride_100mb (25M x i32, 25M reads at stride 4099) | Vec | 3.37 | 133448 |
| cache_stride_100mb | SegVec | 6.12 | 99644 |

## 100 MB working set

With about 100 MB of payload the picture changes (3 runs, machine under load with little free RAM, so treat the exact
figures as rough):

- **Memory:** `SegVec` peaks at about 100 MB, `Vec` at about 133 MB. `Vec` holds the old and the new buffer at the same
  time while it copies, so its peak is about a third above the data; `SegVec` never copies.
- **Sequential reads:** equal (8.2 s both); the loop is limited by something other than the extra segment lookup.
- **Strided reads:** `SegVec` is about 1.8x slower (6.12 s vs 3.37 s). Each read does the `ctlz`, a load from the segment
  table and then the element load, and with a stride that defeats the cache the extra dependent load costs a lot. Not
  investigated further: the generated code's optimisation level and the load on the machine were not controlled.

## Reading it (small workloads)

- Within noise on time: indexing through one `ctlz` and one extra load did not show up against `Vec` in these loops.
- No clear memory win in peak RSS. The issue's argument (abandoned buffers, no in-place growth when two vectors interleave)
  predicts a difference, but `Vec` already frees the old buffer on growth (#363), so the arena reuses it, and RSS is too
  coarse to see the remaining fragmentation. A real answer needs a runtime counter of arena bytes in use and wasted.
- What `SegVec` does change today is semantic, not measured here: `push` under a live `&v[i]` is accepted
  (`programs/build/segvec/push_under_view.bork`) and rejected for `Vec`.

Not decided here: whether `SegVec` should become the default (the issue says "measure, decide"). These numbers do not argue for it.
