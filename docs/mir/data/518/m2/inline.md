Decisions about `<DefaultHasher as Hasher>::write`, the body of SipHash:

| archive | into | decision |
|---|---|---|
| M1 | `write_usize`, for an `ArenaId` | inlined, cost=-14500, threshold=325 |
| Mc | `write_usize`, for an `ArenaId` | **not inlined**, cost=510, threshold=325 |
| Mc | `ArenaId::hash` | **not inlined**, cost=510, threshold=325 |
| Mc | `hash_one` of an `ArenaId` | **not inlined**, cost=395, threshold=325 |
| Mc | `write_u32`, for the seed | **not inlined**, cost=510, threshold=325 |
| Mc | `i32::hash`, for the seed | **not inlined**, cost=510, threshold=325 |
| Mc | `hash_one` of the seed | **not inlined**, cost=395, threshold=325 |
| Mm | `write_usize`, for an `ArenaId` | **not inlined**, cost=510, threshold=325 |
| Mm | `ArenaId::hash` | **not inlined**, cost=510, threshold=325 |
| Mm | `hash_one` of an `ArenaId` | **not inlined**, cost=395, threshold=325 |
| Mm | `write_u32`, for the seed | **not inlined**, cost=510, threshold=325 |
| Mm | `i32::hash`, for the seed | **not inlined**, cost=510, threshold=325 |
| Mm | `hash_one` of the seed | **not inlined**, cost=395, threshold=325 |
| Mcs | `write_usize`, for an `ArenaId` | inlined, cost=-14500, threshold=325 |
| Mms | `write_usize`, for an `ArenaId` | inlined, cost=-14500, threshold=325 |
| M2 | `write_u32`, for the seed | inlined, cost=-14650, threshold=325 |

In `op_ref_pop`, linked with the measured archive:

| archive | instructions of `hash_one` for an `ArenaId`, SipHash | of `DefaultHasher::write` on its own | calls of `write` | calls of that `hash_one` |
|---|---|---|---|---|
| M1 | 90 | - | 0 | 69 |
| Mc | 95 | 132 | 2 | 20 |
| Mm | 95 | 132 | 2 | 59 |
| Mcs | 90 | - | 0 | 22 |
| Mms | 90 | - | 0 | 61 |
| M2 | - | - | 0 | 0 |
