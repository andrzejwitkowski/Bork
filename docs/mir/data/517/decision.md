# #517: proposed decisions (the owner decides; `default` is `none`)

| mechanism | proposal | basis |
|---|---|---|
| CGU=1 alone | REJECT | `op_ref_update` off 1.048, FAIL (`m0`) |
| align, loops of the program | **KEEP**, option | spread 18% to under 1%, resilient (`m0`, `m1`, `m4`) |
| align, functions; align, runtime | REJECT | slower; no effect (`m0`) |
| PGO with CGU=1 | **KEEP**, option for speed | 0.876, all runtime cells PASS (`m2`) |
| PGO as a means of stability | UNRESOLVED in M2, not shown in M4 | more slow files than today (`m2`, `m4`) |
| align + PGO | **KEEP**, option | PASS against `none` in all 10 cells (`m2`) |
| LLD order, own linker script, BOLT | REJECT | no gain (`m0`, `m3`) |

Open: other processors, the `paged` allocator, fields for the layout in the harness (M6), the final `default` (M7), the full campaign (#503).
