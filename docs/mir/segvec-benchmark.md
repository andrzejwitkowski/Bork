# `Vec` vs `SegVec` benchmark (#364)

`tools/bench_segvec.sh BORK [runs]` builds each `tools/bench_segvec/*.bork.in` once per type and reports, per workload:
median run time (the two types alternate in every round, and the raw samples are printed after the table), peak RSS,
and the runtime's arena byte counters (`BORK_ARENA_STATS=1`, one extra untimed run):

- `arena_alloc`: block bytes ever requested from arenas. A copy made while growing counts again, so the buffers `Vec`
  abandons show up here.
- `arena_peak_live`: highest bytes handed out and not yet freed.
- `arena_footprint`: highest memory held from the system (pages, spare pages and large blocks).

Peaks are summed over arenas (each arena's own peak), so for a program that fills one arena they are the program's peaks.
Run on one machine with a debug-built compiler, 3 rounds, no pinning, other load present: treat time differences under
about 5% as noise.

| workload | type | seconds | peak RSS (KB) | arena_alloc | arena_peak_live | arena_footprint |
|---|---|---|---|---|---|---|
| index_heavy (1M elements read 50 times) | Vec | 3.31 | 6580 | 8,388,640 | 6,291,504 | 6,307,840 |
| index_heavy | SegVec | 3.29 | 6204 | 4,194,576 | 4,194,576 | 4,206,592 |
| push_heavy (4M pushes) | Vec | 0.28 | 18288 | 33,554,464 | 25,165,872 | 25,182,208 |
| push_heavy | SegVec | 0.27 | 17468 | 16,777,488 | 16,777,488 | 16,789,504 |
| two_vectors (2 x 2M pushes in one loop) | Vec | 0.28 | 17664 | 33,554,496 | 20,971,616 | 20,992,000 |
| two_vectors | SegVec | 0.27 | 17852 | 16,777,760 | 16,777,760 | 16,789,504 |
| cache_seq_100mb (25M x i32, 4 sequential passes) | Vec | 8.11 | 132956 | 268,435,488 | 201,326,640 | 201,342,976 |
| cache_seq_100mb | SegVec | 8.01 | 99724 | 134,218,000 | 134,218,000 | 134,230,016 |
| cache_stride_100mb (25M reads at stride 4099) | Vec | 3.28 | 133728 | 268,435,488 | 201,326,640 | 201,342,976 |
| cache_stride_100mb | SegVec | 3.29 | 99664 | 134,218,000 | 134,218,000 | 134,230,016 |

## Reading it

- **Time:** no difference within noise on any workload, including the 100 MB sequential and strided ones. The extra
  `ctlz` and segment-table load did not show up. An earlier single sequential run of the strided workload showed `SegVec`
  1.8x slower; with alternating rounds both types sit at 3.23-3.35 s in every round, so that run was load noise, not a
  cost of `SegVec`.
- **Memory:** `SegVec` allocates about half the bytes (`arena_alloc`) because it never copies: `Vec` requests 2x the final
  size over its lifetime, `SegVec` about 1x. Its peak live bytes and footprint are lower too (16.8 MB vs 21.0 MB for two
  vectors in a loop, 134 MB vs 201 MB at 100 MB of payload). The `Vec` peak is the old and the new buffer alive together
  while it grows. `SegVec` pays up to the last segment's unused tail (the 134 MB figure for 100 MB of data).
- **What `Vec` already fixed:** since #363 `Vec` frees the old buffer, which is why peak RSS differs by one third rather
  than by the full `arena_alloc` ratio, and why the two-vectors case shows no RSS difference.
- `push` under a live `&v[i]` is accepted for `SegVec` and rejected for `Vec` (`programs/build/segvec/push_under_view.bork`).

Not decided here: whether `SegVec` should become the default (the issue says "measure, decide"). These numbers argue for a
real memory saving at no measured time cost on these loops; indexing patterns that defeat the segment-table load (very
small vectors indexed in a tight inner loop, for example) were not measured.
