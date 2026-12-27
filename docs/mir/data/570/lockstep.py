"""lockstep.py BASE.txt NEW.txt [PROOFS.tsv] : the steps of lockstep.rs before and after `Pv::Many`. NEW may prove less. Until something is `Many` both prove the same.
What NEW proves and BASE does not has to be explained, every answer for itself, by two runs of the same steps with one cause taken away:
  1. BASE without its limit of ways proves it as well: so the limit, and nothing else, is why BASE does not;
  2. NEW does not prove it when a proven field read through a `Many` holder is no way out: so that field, and nothing else, is why NEW does;
and by the two steps where it happened: a collapse in BASE, and the read of a field through a `Many` holder in NEW, neither later than the answer. PROOFS.tsv gets a line for each.
Without all of it the difference is NOT EXPLAINED.
The exit code, and the word after RESULT in the last line: 0 explained. 10 unexplained: there is a difference without a proof, and nothing else ends with 10. 2 input: a file is not whole, or
the two are not of the same steps. 3 few: every difference is explained, but fewer than half of the random sequences reach `Many`. 1 without a RESULT is Python: this script crashed."""
import collections, re, sys
RANK = {'sp': '01', 'protected': '01', 'claims': '10', 'instance': '-oc', 'identity': 'UOC'}                       # from proves nothing to proves most
NAMES = ('sp', 'protected', 'claims', 'in A', 'in B', 'in the root', 'identity'); KEYS = ('sp', 'protected', 'claims', 'instance', 'instance', 'instance', 'identity')
ANSWER = r'[01]{3}[-oc]{3}[UOC]'; STEP = r'(?:-|\d+)'
CELL = {'before': re.compile(rf'({ANSWER}),({ANSWER}|\?),({STEP})()'), 'after': re.compile(rf'({ANSWER}),({ANSWER}),({STEP}|\*),([01])')}
def stop(why): print(f'FAIL: {why}\nRESULT input'); sys.exit(2)
def rank(q, a): return RANK[KEYS[q]].index(a[q])

def load(path, side):
    """The steps of a whole file, in the order lockstep.rs takes them; anything else is no result."""
    def fail(why): stop(f'{path}: {why}')
    try: *rows, rest = open(path).read().split('\n')
    except (OSError, UnicodeError) as e: fail(str(e))
    if rest or len(rows) < 2: fail(f'the last line is not whole: {rest[:80]!r}')
    head, end, rows = rows[0].split(' '), rows[-1], rows[1:-1]
    if len(head) != 6 or head[:3] != ['HEAD', 'lockstep', side] or not (head[4] + head[5]).isdigit(): fail(f'the head is not that of a run {side}: {" ".join(head)[:80]}')
    if end != f'END {len(rows)}': fail(f'the last line is {end!r} after {len(rows)} steps')
    if len(rows) != int(head[4]) * int(head[5]): fail(f'{len(rows)} steps, not {head[4]} times {head[5]}')
    steps = int(head[5]); out = []
    for k, r in enumerate(rows):
        r = r.split(' ')
        if len(r) != 10 or r[:2] != [str(k // steps + 1), str(k % steps)] or r[9] not in ('0', '1'): fail(f'step {k % steps} of sequence {k // steps + 1} is not there, or not readable: {" ".join(r)[:80]}')
        cells = [CELL[side].fullmatch(c) for c in r[4:9]]
        if None in cells: fail(f'sequence {r[0]} step {r[1]}: {r[4 + cells.index(None)]}')
        out.append((r[:4], [c.groups() for c in cells], r[9] == '1'))
    return head[3:], out

def explain(q, step, old, new):
    """Why NEW may prove this; or what is missing."""
    (base, free, collapse, _), (now, without, field, _) = old, new
    if free == '?': return 'too many ways to know what BASE proves without a limit'
    if rank(q, free) < rank(q, now): return f'BASE does not prove it without a limit either ({free})'
    if rank(q, without) > rank(q, base): return f'NEW proves it without the field too ({without})'
    if not collapse.isdigit() or int(collapse) > step: return 'nothing collapsed in BASE'
    if field != '*' and (not field.isdigit() or int(field) > step): return 'no field was read through `Many`'

def main(old, new, proofs=None):
    (h, a), (g, b) = load(old, 'before'), load(new, 'after')
    if h != g: stop(f'not the same steps: {h} and {g}')
    same = less = 0; proven, bad, lost = [], [], set()
    for (x, xs, _), (y, ys, many) in zip(a, b, strict=True):
        if x != y: stop(f'not the same steps: {x} and {y}')
        if many: lost.add(x[0])
        for l, o, n in zip('xyhgo', xs, ys):
            if o[0] == n[0]: same += 1; continue
            at = f'{l} {" ".join(x)}: {",".join(o[:3])} -> {",".join(n)}'
            if x[0] not in lost: bad.append(f'{at}: a difference before anything is `Many`'); continue
            up = [q for q in range(7) if rank(q, n[0]) > rank(q, o[0])]
            if not up: less += 1; continue
            why = {NAMES[q]: w for q in up if (w := explain(q, int(x[1]), o, n))}
            if why: bad.append(f'{at}: ' + '; '.join(f'{q}: {w}' for q, w in why.items()))
            else: proven.append((x[0], x[1], x[2], l, ', '.join(NAMES[q] for q in up), o[0], o[1], o[2], n[0], n[1], n[2]))
    print(f'{h[0]}: {h[1]} sequences, {len(a)} steps, {len(lost)} sequences reach Many')
    print(f'answers about an object: {same} the same, {less} NEW proves less, {len(proven)} T17 proven, {len(bad)} NOT EXPLAINED')
    if proofs: open(proofs, 'w').write('# sequence, step, operation, object, what NEW proves and BASE does not; BASE, BASE without a limit, step of its last collapse; NEW, NEW with the fields shut, step of the field (*: several, each enough)\n' + ''.join('\t'.join(p) + '\n' for p in proven) + f'END {len(proven)}\n')
    print('\n'.join('  NOT EXPLAINED ' + l for l in bad[:20]), end='\n' if bad else '')
    few = h[0] == 'random' and 2 * len(lost) < int(h[1])
    print(f'RESULT unexplained {len(bad)}' if bad else 'RESULT few' if few else 'RESULT explained'); sys.exit(10 if bad else 3 if few else 0)
if __name__ == '__main__': main(*sys.argv[1:])
