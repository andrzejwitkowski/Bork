"""test_lockstep.py [BASE NEW] : lockstep.py against files that are not whole and against differences that have no proof. A second, no compiler. With the two directories of lockstep.sh also
the scenarios of lockstep.rs, where the real compilers made the steps. Exit 1 if something is excused that has no proof, or something that has one is not."""
import pathlib, subprocess, sys, tempfile
HERE = pathlib.Path(__file__).parent; failed = 0
def check(name, ok, said=''):
    global failed; failed |= not ok; print('ok  ' if ok else 'FAIL', name, '' if ok else said)
def lockstep(*args): r = subprocess.run([sys.executable, '-I', str(HERE / 'lockstep.py'), *map(str, args)], capture_output=True, text=True); return r.returncode, r.stdout + r.stderr
NO, YES = '001---U', '111c--C'                                     # nothing is proven; accepted, protected, and in A now (storing it is a claim in both)
def cells(first, side): return ' '.join([first] + [f'{NO},{NO},-' + (',0' if side == 'after' else '')] * 4)
def file(side, first, many='0110', name='random', sequences=2):
    """Two sequences of two steps. `first`: the cell of the first object at the last step."""
    rest = {'before': f'{NO},{NO},-', 'after': f'{NO},{NO},-,0'}[side]
    rows = [f'{q} {s} join 0 {cells(first if (q, s) == (2, 1) else rest, side)} {many[(q - 1) * 2 + s] if side == "after" else 0}' for q in (1, 2) for s in (0, 1)]
    return '\n'.join([f'HEAD lockstep {side} {name} {sequences} 2', *rows, f'END {len(rows)}']) + '\n'
OLD, NEW = f'{NO},{YES},1', f'{YES},{NO},1,0'
with tempfile.TemporaryDirectory() as t:
    t = pathlib.Path(t); old, new = t / 'old', t / 'new'
    def compare(name, a, b, code, words, *more):
        old.write_text(a); new.write_text(b); got = lockstep(old, new, *more); check(name, got[0] == code and words in got[1], got)
    whole_old, whole_new = file('before', OLD), file('after', NEW)
    compare('the same answers', file('before', f'{NO},{NO},-'), file('after', f'{NO},{NO},-,1'), 0, '20 the same, 0 NEW proves less, 0 T17 proven, 0 NOT EXPLAINED')
    compare('NEW proves less', file('before', f'{YES},{YES},-'), file('after', f'{NO},{NO},-,1'), 0, '1 NEW proves less, 0 T17')
    compare('a difference with its proof', whole_old, whole_new, 0, '1 T17 proven, 0 NOT EXPLAINED', t / 'proofs')
    check('its proof is written down', (t / 'proofs').read_text().split('\n')[1:3] == [f'2\t1\tjoin\tx\tsp, protected, in A, identity\t{NO}\t{YES}\t1\t{YES}\t{NO}\t1', 'END 1'], (t / 'proofs').read_text())
    compare('several fields, each enough', whole_old, file('after', f'{YES},{NO},*,0'), 0, '1 T17 proven, 0 NOT')
    for name, a, b, words in (
        ('an ordinary unproven way, no collapse', f'{NO},{NO},-', NEW, 'BASE does not prove it without a limit'),
        ('an ordinary unproven way, and a collapse elsewhere', f'{NO},{NO},1', NEW, 'BASE does not prove it without a limit'),
        ('too many ways to know', f'{NO},?,1', NEW, 'too many ways to know'),
        ('no field is the reason', OLD, f'{YES},{YES},-,0', 'NEW proves it without the field'),
        ('the field is the reason for a part only', OLD, f'{YES},101---U,1,0', 'sp: NEW proves it without the field'),
        ('the limit is the reason for a part only', f'{NO},111---U,1', NEW, 'in A: BASE does not prove it without a limit'),
        ('nothing had collapsed', f'{NO},{YES},-', NEW, 'nothing collapsed'), ('the collapse came later', f'{NO},{YES},2', NEW, 'nothing collapsed'),
        ('no field was read', OLD, f'{YES},{NO},-,0', 'no field was read'), ('the field was read later', OLD, f'{YES},{NO},2,0', 'no field was read'),
        ('BASE knew an earlier instance', f'111o--O,{YES},1', f'{YES},111o--O,1,1', None)):
        if words is None: compare('an earlier instance taken for the current one, with its proof', file('before', a), file('after', b), 0, '1 T17 proven, 0 NOT')
        else: compare(name, file('before', a), file('after', b), 10, words)
    compare('a difference before anything is Many', whole_old, file('after', NEW, '1100'), 10, 'before anything is `Many`')
    compare('few sequences reach Many', file('before', f'{NO},{NO},-'), file('after', f'{NO},{NO},-,0', '0000'), 3, 'RESULT few')
    a, b = whole_old.split('\n'), whole_new.split('\n')
    text = lambda rows: '\n'.join(rows)
    for name, rows in {'cut off in a line': text(b)[:-20], 'cut off after a line': text(b[:4]) + '\n', 'no last line': text(b[:-2]) + '\n', 'a last line of another count': text(b[:-2] + ['END 3', '']), 'something behind the last line': text(b) + b[1] + '\n',
                       'a step too few': text(b[:2] + b[3:-2] + ['END 3', '']), 'a step twice': text(b[:3] + b[2:3] + b[4:]), 'steps in another order': text(b[:1] + [b[2], b[1]] + b[3:]), 'a cell that is not readable': whole_new.replace(NEW, 'yes', 1),
                       'something behind the last line, cut off': text(b) + '2 0 joi', 'its last line cut off': whole_new[:-1], 'a head without numbers': whole_new.replace(' 2 2\n', ' two 2\n', 1), 'nothing in it': '', 'no head': text(b[1:]), 'a file of the other side': whole_old}.items():
        compare(f'NEW has {name}', whole_old, rows, 2, 'RESULT input')
    old.write_text(whole_old); new.unlink(); got = lockstep(old, new); check('there is no NEW', got[0] == 2 and 'RESULT input' in got[1], got)
    compare('BASE has no last line', text(a[:-2]) + '\n', whole_new, 2, 'RESULT input')
    # Alike in both, so that comparing the two would not tell.
    compare('both stop early', text(a[:4] + ['END 3', '']), text(b[:4] + ['END 3', '']), 2, 'RESULT input')
    compare('both have a step twice', text(a[:2] + a[1:2] + a[3:]), text(b[:2] + b[1:2] + b[3:]), 2, 'RESULT input')
    compare('another operation at a step', whole_old, whole_new.replace('1 1 join', '1 1 load'), 2, 'FAIL: not the same steps')
    compare('another state at a step', whole_old, whole_new.replace('1 1 join 0', '1 1 join 2'), 2, 'FAIL: not the same steps')
    compare('another set of sequences', whole_old, file('after', NEW, name='other'), 2, 'FAIL: not the same steps')
if len(sys.argv) == 3:
    base, new = map(pathlib.Path, sys.argv[1:]); names = sorted(p.name for p in base.glob('*-*.txt'))
    check('nine scenarios in both versions', len(names) == 9 and names == sorted(p.name for p in new.glob('*-*.txt')), names)
    for n in names:
        code, said = lockstep(base / n, new / n); proven, bad = (int(said.split(f' {w}')[0].split()[-1]) for w in ('T17 proven', 'NOT EXPLAINED'))
        planted = [l for l in said.split('\n') if l.startswith('  NOT EXPLAINED')]
        if n.startswith('right'): check(f'{n[:-4]}: {proven} proven', code == 0 and 'RESULT explained' in said and proven > 0 and bad == 0, said)
        else: check(f'{n[:-4]}: what is planted has no proof, the {proven} before it have one', code == 10 and 'RESULT unexplained 1' in said and proven > 0 and bad == 1 and ' planted ' in planted[0], said)
sys.exit(failed)
