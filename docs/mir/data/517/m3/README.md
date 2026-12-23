# #517 M3: BOLT, LLD order, linker script

    BOLT: REJECT.  LLD symbol order: REJECT.  Own linker script: REJECT
    Nothing was added to the product

**BOLT** (gate in `GATES.md`, rows in `bolt.md`): 30 copies x 3 runs x 4 cells, against its own input P+q.

- Speed: 0.999 (0.988-1.010) in the geometric mean. The gate asked for 0.97.
- Slow files: 2 of 120 (0.5-5.9%) against 11 of 120 for P+q (5.2-15.7%). The intervals overlap, so this gate is not met either. Plain P, without the relocations BOLT needs, had 3 of 120.
- The worst file of P+bolt was 1.28 times the median, so it does not remove the tail. M0 had suggested it might, from 24 files.
- It would also add 0.1 s to every link, a tool users do not have, and lost debug information.

**LLD symbol order** (`../m0`, section 5): 0.988-1.000 of CGU=1 and 0.988-1.018 of PGO, no steadier. **Linker script**: GNU ld already groups `.text.hot` and `.text.unlikely`.

Limits: one Zen 5; BOLT 22.1.2 with a profile sampled through branch records from the training programs; one function order.
