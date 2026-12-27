"""counters.py r3|k COUNTERS.tsv: the bounds of section 9 of the plan. H, the height of the facts of one variable, is 41 for both models here (8 + 8 + 8 targets, unknown, 16 marks)."""
import sys
variant, H, bad, rows = sys.argv[1], 41, 0, []
for l in open(sys.argv[2]):
    f = l.rstrip('\n').split('\t')
    if len(f) < 5: print('no answer:', l.strip()); bad += 1; continue
    shape, n, E, blocks, visits, joins, requeues, clones, grows, steps, ms, found = f[1], *map(int, f[2:])
    # The verification analyses the body twice (leases, safepoints): the bounds are those of one analysis.
    assert visits % 2 == 0 or shape == "readers" or variant == "k"
    visits, joins, requeues, clones, grows, steps = (x / 2 for x in (visits, joins, requeues, clones, grows, steps))
    ok = {'independent': grows <= 2 * n and steps == 0, 'chain': steps <= H * E, 'cycle': steps <= H * E, 'readers': visits <= blocks + n * (1 + H), 'calls': grows <= 4 and steps == 0, 'no-handles': grows == 0 and steps == 0}[shape]
    bad += not ok
    print(f'{variant} {shape:12} N={n:<6} blocks {blocks:<6} visits {visits:<7g} joins {joins:<7g} requeues {requeues:<7g} state copies {clones:<7g} growths {grows:<7g} steps {steps:<8g} (bound {H * E if E else "-"}) {ms} ms{"" if found == 0 else f", refused ({found})"} {"" if ok else "OVER THE BOUND"}')
sys.exit(bool(bad))
