# `ref_graph` benchmark — SmallArena vs Paged (#393 / RFC 0008 A6)

## Architecture

- Dynamic arenas (`DynamicFree`, `DynamicScoped`) start as **Small** unless `BORK_ARENA_PAGED` is set in the environment when `RuntimeState` is created.
- Lexical arenas remain **Paged**. `DomainRoot` holds a `Payload` for its drop registry with no Small blocks and no Paged `Arena`.
- Small arenas draw fixed-capacity blocks (`16, 32, 64, 128, 256, 512, 1024, 2048 B`) from 8 lazily initialized per-domain `Arena` instances inside `ArenaPool.classes`. Every block in class `c` is aligned to `cap = 16 << c`, so free-list pops and newest-page bumps never scan older pages or skip misaligned entries.
- Promotion Small → Paged happens on the 5th live block (`SMALL_BLOCKS = 4`), `size > 2048`, or `align > 2048`. Existing Small blocks stay at their addresses and are released to their size classes on `free` or arena destruction.
- `ArenaControl` keeps hot fields inline in `HashMap<ArenaId, ArenaControl>` (64 B on 64-bit) and moves cold fields (`small`, `paged`, `drops`) into `Option<Box<Payload>>` (112 B on 64-bit). Dead controls retained by `weak_count > 0` release their `Payload` and Small blocks immediately. Per Plan v6 §3, this intentionally keeps `HashMap<ArenaId, ArenaControl>` instead of introducing a separate indexed slab.

## Metadata sizes (64-bit, verified by `hot_metadata_sizes` and `trace::tests`)

| Type | Size | Target |
|---|---:|---:|
| `ArenaControl` | 64 B | ≤ 64 B |
| `BlockRef` | 16 B | 16 B |
| `SmallPayload` | 80 B | 80 B |
| `Payload` | 112 B | ≤ 112 B |
| `DropEntry` | 32 B | 32 B |

## Metric definitions and limitations

Printed on stderr when `BORK_ARENA_STATS` is set:

- `bork arena stats: arenas= allocated_bytes= peak_live_bytes= peak_footprint_bytes=`
  - `arenas`: number of physical Paged `Arena` instances (pooled + live).
  - `allocated_bytes`: cumulative logical `block_size` bytes across Paged and Small.
  - `peak_live_bytes`: sum of per-arena Paged `peak_live` + shared Small logical `small_peak_live` (not a global simultaneous peak across both).
  - `peak_footprint_bytes`: sum of per-arena Paged `peak_footprint` + per-class `peak_footprint`.
- `bork arena meta: peak_controls= controls_capacity= peak_controls_capacity= live_payloads= peak_payloads= class_reserved_bytes= class_live_bytes= drop_capacity_bytes= peak_drop_capacity_bytes= meta_bytes= dynamic_small= dynamic_paged=`
  - `dynamic_small` / `dynamic_paged`: counts of dynamic arenas (excluding lexical and `DomainRoot`) that stayed Small vs started or promoted to Paged.
  - `meta_bytes` (reported below as `meta_at_teardown`) is measured at `RuntimeState::drop`, so it reflects teardown state (peaks are reported separately). Structural lower-bound estimate: `controls.capacity() * (size_of::<ArenaId>() + size_of::<ArenaControl>() + 1) + live_payloads * size_of::<Payload>() + drop_capacity_bytes + paged_allocator_metadata + class_allocator_metadata + arena_pool_metadata`.
  - Class backing pages remain retained inside the runtime domain until `RuntimeState::drop` even when `class_live_bytes = 0` (span reclamation is out of scope for #393).
  - Because `Box<Page>` is only 16-byte aligned, classes 1024 B and 2048 B can waste up to 1 block per page (`ref_graph` nodes use classes ≤ 256 B and are unaffected).
  - `tools/bench_ref_graph.sh` checks `peak_controls >= nodes` as a heuristic guard (not a formal proof against grouping).
  - It excludes physical `4096 B` page buffers, malloc headers, allocator fragmentation, and exact hashbrown bucket layout; inline class `Arena` structs are not double-counted.
  - In `debug-runtime`, `Arena::debug_page` performs a linear page scan (debug-only; excluded from release).

## Environment

- Machine: Linux 7.0.0-44-generic x86_64, AMD Ryzen AI 9 HX 470 w/ Radeon 890M (24 threads), 30 GiB RAM
- Available RAM during run: ~3.7–3.9 GiB (swap 511 MiB / 511 MiB full)
- Compiler: `rustc 1.97.1 (8bab26f4f 2026-07-14)`, `bork` debug build (`--features codegen`, LLVM 23)
- GC settings: `BORK_ADAPTIVE_GC=off BORK_ADAPTIVE_GC_EAGER=0`
- Allocator toggle: `BORK_ARENA_PAGED=1` (Paged) vs unset (Small)

## Results: `ref_graph` (`tools/bench_ref_graph.sh`)

### 1,000 nodes (5 alternating rounds)

| mode | med_s | max_rss_kb | allocated | peak_live | reserved | class_res | class_live | peak_ctrl | peak_ctrl_cap | peak_payload | peak_drop | meta_at_teardown |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| paged | 0.00 | 7524 | 56064 | 56064 | 4136960 | 0 | 0 | 1005 | 1792 | 1005 | 128512 | 322642 |
| small | 0.00 | 3380 | 56064 | 56064 | 73728 | 32768 | 0 | 1005 | 1792 | 1005 | 128512 | 128115 |

Raw samples:
```text
round 0  paged  0.00s  peak_rss=7380KB  (paged ran first)
round 0  small  0.00s  peak_rss=3380KB  (small ran second)
round 1  small  0.00s  peak_rss=3192KB  (small ran first)
round 1  paged  0.00s  peak_rss=7524KB  (paged ran second)
round 2  paged  0.00s  peak_rss=7364KB  (paged ran first)
round 2  small  0.00s  peak_rss=3336KB  (small ran second)
round 3  small  0.00s  peak_rss=3172KB  (small ran first)
round 3  paged  0.00s  peak_rss=7180KB  (paged ran second)
round 4  paged  0.00s  peak_rss=7368KB  (paged ran first)
round 4  small  0.00s  peak_rss=3156KB  (small ran second)
```

### 100,000 nodes (5 alternating rounds)

| mode | med_s | max_rss_kb | allocated | peak_live | reserved | class_res | class_live | peak_ctrl | peak_ctrl_cap | peak_payload | peak_drop | meta_at_teardown |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| paged | 0.36 | 482924 | 5600064 | 5600064 | 412016640 | 0 | 0 | 100005 | 229376 | 100005 | 12800512 | 37690810 |
| small | 0.24 | 62852 | 5600064 | 5600064 | 5644288 | 3227648 | 0 | 100005 | 229376 | 100005 | 12800512 | 16650849 |

Raw samples:
```text
round 0  paged  0.40s  peak_rss=482816KB  (paged ran first)
round 0  small  0.25s  peak_rss=62852KB  (small ran second)
round 1  small  0.24s  peak_rss=62664KB  (small ran first)
round 1  paged  0.37s  peak_rss=482708KB  (paged ran second)
round 2  paged  0.36s  peak_rss=482756KB  (paged ran first)
round 2  small  0.24s  peak_rss=62800KB  (small ran second)
round 3  small  0.24s  peak_rss=62612KB  (small ran first)
round 3  paged  0.36s  peak_rss=482764KB  (paged ran second)
round 4  paged  0.35s  peak_rss=482924KB  (paged ran first)
round 4  small  0.24s  peak_rss=62464KB  (small ran second)
```

### 1,000,000 nodes (Small only — Paged 1M skipped)

Paged 1M was **not executed** because only ~3.9 GiB of RAM was available (below the 6 GiB safety minimum) and swap was full; extrapolating from 100k, Paged 1M requires ~4.8 GB RSS. Small 1M (single timed run + separate stats run):

| mode | time_s | peak_rss_kb | allocated | peak_live | reserved | class_res | class_live | peak_ctrl | peak_ctrl_cap | peak_payload | peak_drop | meta_at_teardown |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| small | 3.01 | 513852 | 56000064 | 56000064 | 56270848 | 32251904 | 0 | 1000005 | 1835008 | 1000005 | 128000512 | 126525199 |

## Results: `small_arena_churn` & 1M complexity check (`--release`)

- `small_arena_churn` (10,000 live arenas × 100 replacement rounds = 1,010,000 arenas, mixed classes 16–2048 B + promoted arenas):
  - `elapsed=0.171s`, `peak_rss_kb=17776` (17.4 MiB)
  - `pages_after_fill=1939`, `pages_end=2193`, `max_pages=2193`
  - `pages_per_class=[9, 11, 22, 44, 89, 199, 448, 1371]`
  - `reused_pops=1092832`, `page_bumps=11857` (98.9% free-list reuse)
  - `controls_cap=15476`, `peak_controls_cap=28672`
  - After full teardown: `live_payloads=1`, `class_live=0`, `small_live=0`
- `small_allocator_mixed_classes_scale_linearly_1m`: passed in `0.15s` with bounded probes (`free_probes + page_probes <= 2 * 1_000_000`).

## Remaining status for A6

Run `tools/bench_ref_graph.sh target/debug/bork 5 1000000` on a host with ≥ 6 GiB available RAM to record paired Paged vs Small 1M samples before closing A6. (Both `RUNS` and `NODES` are required arguments.)
