# #517: decisions of the owner, 2026-12-23

| mechanism | decision | basis |
|---|---|---|
| `align`, loops of the program | **KEEP**, opt-in | spread 18% to under 1%, resilient (`m0`, `m1`, `m4`) |
| `pgo`, PGO with CGU=1 | **KEEP**, opt-in, for speed only | 0.876, all runtime cells PASS (`m2`) |
| `align,pgo` | **KEEP**, opt-in | PASS against `none` in all 10 cells; UNRESOLVED against `pgo` alone in two (`m2`) |
| CGU=1 without PGO | REJECT | `op_ref_update` off 1.048, FAIL (`m0`) |
| BOLT | REJECT | 0.999, the tail not reliably smaller (`m3`) |
| LLD symbol order, own linker script | REJECT | no gain (`m0`, `m3`) |
| aligned functions, aligned runtime | REJECT | slower; no effect (`m0`) |

`default` is `none`.

The harness (M6) records and checks the layout of every program: `docs/mir/adaptive-benchmark.md`, mutations in `m6/mutations.txt`.

**Known price of `pgo`:** its files vary more than those of the ordinary runtime. 5-6% of the copies run over 5% slower than the median copy (ordinary: 0.3-1.7%), and the worst copy of `adaptive_churn` took 1.393 times the time of today's runtime. PGO does not solve the stability of the runtime.

## The performance exception of #516

Closed by the owner **for the archive of `build.rs`**: `op_ref_update` rc 1.000 (0.993-1.007) and rc-hybrid 0.996 (0.988-1.003), both PASS (`m4/pr516.md`).

- This is a new measurement on the archive users get, on this host.
- The old result on the archive of `cargo build --release` was not measured again and stays as it was, UNRESOLVED.
- It does not show that the runtime is insensitive to layout in general.
- No other open cell is closed by it. The acceptance of ADP-M9 is the business of #503.

Open: other processors, the `paged` allocator, a change of `default`, the full campaign (#503, with a profile made again for the final runtime).
