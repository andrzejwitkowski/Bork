"""compare.py DIR r3|k BASE_DIR: what a variant answers (run.sh DIR) against expected.tsv, which was frozen before its code. Exit 1 if a row is not as expected, if the corpus or the flips
differ from the baseline, or if a plan is accepted that the baseline refuses. A run of an accepted program has to give the right exit code everywhere, unless expected.tsv calls it a limit."""
import pathlib, sys
new, variant, base = pathlib.Path(sys.argv[1]), sys.argv[2], pathlib.Path(sys.argv[3]); here = pathlib.Path(__file__).parent
load = lambda f: [l.split('\t') for l in open(f).read().split('\n')]
col = {'r3': 2, 'k': 3}[variant]; bad = []
want = {r[0]: r for r in load(here / 'expected.tsv') if len(r) > 4 and not r[0].startswith('#')}
case = lambda d: {r[1]: r for x in 'pm' for r in load(d / f'{x}.tsv') if r[0] == 'CASE'}
got, was = case(new), case(base)
for n, w in want.items():
    if n.startswith('search:'): continue
    g = got[n]
    if g[4] != w[col]: bad.append(f'{n}: {g[4]}, expected {w[col]} | {" ; ".join(g[7:])[:300]}')
    if g[4] == 'accepted' and 'limit' not in w[4] and {x.strip() for x in g[6].split(' / ')} != {g[5]}: bad.append(f'{n}: accepted and runs wrong: {g[6][:200]}')
for n, g in got.items():
    if g[4] == 'accepted' and was[n][4] != 'accepted': bad.append(f'{n}: NEW ACCEPTANCE')
    if n not in want and g[4] != was[n][4]: bad.append(f'{n} (hypotheses): {was[n][4]} -> {g[4]} | {" ; ".join(g[7:])[:200]}')
a, b = ({r[1]: tuple(r[2:4]) for r in load(d / 'search.tsv') if len(r) > 3} for d in (new, base)); rows = {n: a[n] for n in b if a[n] != b[n]}
for n, w in want.items():
    if n.startswith('search:') and ', '.join(rows.pop(n[7:], b[n[7:]])) != w[col]: bad.append(f'{n}: {a[n[7:]]}, expected {w[col]}')
bad += [f'search:{n}: {b[n]} -> {r}, not expected' for n, r in rows.items()]
for f in ('corpus.tsv', 'flip.tsv', 'flip_run.tsv'):
    if (new / f).read_text() != (base / f).read_text(): bad.append(f'{f} differs from the baseline')
if (new / 'b.tsv').exists():
    say = {r[0]: r for r in load(here / 'cases-b.tsv') if len(r) > 4}
    for r in load(new / 'b.tsv'):
        if r[0] != 'CASE': continue
        one = say[r[1]][4].split('/')[-1 if variant == 'k' else 0]
        if r[4] != one: bad.append(f'{r[1]}: {r[4]}, expected {one} | {" ; ".join(r[7:])[:240]}')
print('\n'.join(bad)); print(f'{variant}: {len(want)} rows, {len(bad)} not as expected'); sys.exit(bool(bad))
