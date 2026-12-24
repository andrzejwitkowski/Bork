Hashes per iteration (all maps, growth included) and borrows of `RUNTIME`.

| cell | A | B1 | B2 | B3 | B | X | BX | B/A | BX/A | borrows A | borrows B |
|---|---|---|---|---|---|---|---|---|---|---|---|
| upd/off | 38 | 28 | 37 | 38 | 27 | 37 | 27 | 0.71 | 0.71 | 33 | 22 |
| upd/rc | 54 | 44 | 47 | 54 | 37 | 53 | 36 | 0.69 | 0.67 | 41 | 28 |
| upd/rc-hybrid | 54 | 44 | 47 | 54 | 37 | 53 | 36 | 0.69 | 0.67 | 41 | 28 |
| upd/tracing | 42 | 32 | 41 | 42 | 31 | 42 | 31 | 0.74 | 0.74 | 45 | 32 |
| pre/off | 61 | 33 | 61 | 61 | 33 | 61 | 33 | 0.54 | 0.54 | 41 | 24 |
| pre/rc | 61 | 33 | 61 | 61 | 33 | 61 | 33 | 0.54 | 0.54 | 45 | 24 |
| pop/off | 125 | 87 | 125 | 125 | 87 | 125 | 87 | 0.70 | 0.70 | 105 | 75 |
| pop/rc | 125 | 87 | 125 | 125 | 87 | 125 | 87 | 0.70 | 0.70 | 111 | 75 |
| churn/off | 78 | 51 | 77 | 78 | 50 | 72 | 45 | 0.64 | 0.57 | 56 | 35 |
| churn/rc | 123 | 96 | 109 | 123 | 82 | 122 | 81 | 0.67 | 0.66 | 89 | 63 |
| churn/rc-hybrid | 121 | 94 | 108 | 121 | 81 | 120 | 80 | 0.67 | 0.66 | 89 | 63 |
| churn/tracing | 98 | 71 | 97 | 98 | 70 | 98 | 70 | 0.71 | 0.71 | 89 | 63 |
| noalloc/off | 108 | 77 | 103 | 108 | 72 | 103 | 72 | 0.67 | 0.67 | 87 | 62 |
| noalloc/rc | 140 | 109 | 122 | 140 | 91 | 138 | 89 | 0.65 | 0.64 | 117 | 87 |
| noalloc/rc-hybrid | 140 | 109 | 122 | 140 | 91 | 138 | 89 | 0.65 | 0.64 | 117 | 87 |
| phased/rc | 41 | 33 | 34 | 40 | 28 | 41 | 27 | 0.69 | 0.66 | 38 | 31 |
| vec/rc | 34661 | 34642 | 29169 | 29865 | 24355 | 29183 | 18877 | 0.70 | 0.54 | 94 | 75 |
| hcycle/rc | 18827 | 18779 | 15795 | 16426 | 13346 | 15824 | 10343 | 0.71 | 0.55 | 176 | 132 |
| hlex/rc | 251 | 203 | 219 | 251 | 171 | 250 | 167 | 0.68 | 0.67 | 172 | 128 |
| fanout/rc | 121 | 91 | 108 | 120 | 77 | 118 | 74 | 0.64 | 0.62 | 73 | 47 |
| arena/rc | 24 | 24 | 24 | 24 | 24 | 24 | 24 | 1.00 | 1.00 | 24 | 21 |

Sizes of the analysed sets, archive A (`sizes.py`):

    churn/rc S analyses 2000 largest 2 {'1-3': 2000}
    hlex/rc S analyses 2000 largest 2 {'1-3': 2000}
    hlex/rc full analyses 1 largest 3000 {'over 448': 1}
    hcycle/rc S analyses 401 largest 3000 {'1-3': 200, 'over 448': 201}
    hcycle/rc full analyses 1 largest 3000 {'over 448': 1}
    vec/rc S analyses 201 largest 3000 {'over 448': 201}
    vec/rc full analyses 1 largest 3000 {'over 448': 1}
    phased/rc full analyses 1 largest 30000 {'over 448': 1}
    fanout/rc S analyses 1 largest 100001 {'over 448': 1}
    upd/rc S analyses 1 largest 0 {'1-3': 1}
    noalloc/rc full analyses 1 largest 2000 {'over 448': 1}
    churn/rc/256/64 S analyses 182 largest 22 {'4-28': 182}
    hcycle/rc/256/64 S analyses 45 largest 3000 {'29-448': 14, 'over 448': 31}
    hcycle/rc/256/64 full analyses 1 largest 3004 {'over 448': 1}
    vec/rc/256/64 S analyses 11 largest 3000 {'29-448': 1, 'over 448': 10}
    vec/rc/256/64 full analyses 1 largest 3000 {'over 448': 1}
    hcycle/rc-hybrid S analyses 401 largest 3000 {'1-3': 200, 'over 448': 201}
    hcycle/rc-hybrid full analyses 101 largest 3004 {'over 448': 101}
