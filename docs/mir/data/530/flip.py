"""flip.py BASE.tsv NEW.tsv EXPECTED.tsv : where two versions of the verifier answer differently about a planner mistake (flip.rs).

Every difference has to be a line of EXPECTED: path, body, arena, class, `old -> new`, and the reason, tab separated (`#`: a comment). Exit 1 if a difference is not there, if one that is there did
not happen, or if a file is not complete: a line that cannot be read, the same case twice, a case or a program without its lines, another set of cases. Exit 2 for a wrong call.
What is compared is what two verifiers say. It proves nothing about either of them: flip_run.rs asks the runtime."""
import collections, pathlib, sys

STATUS = {'frontend': 'refused by the front end', 'mono': 'refused by the monomorphization', 'mir': 'no MIR is built', 'no-arena': 'no free arena', 'arenas': 'every free arena edited'}
VERDICTS = ('accepted', 'refused')

class Bad(Exception): pass

def need(ok, what):
    if not ok: raise Bad(what)

def number(text, where):
    need(text.isascii() and text.isdigit(), f'{where}: not a number: {text!r}')
    return int(text)

def rows(file):
    try: text = pathlib.Path(file).read_text('utf-8')
    except (OSError, UnicodeDecodeError) as e: raise Bad(f'{file}: {e}')
    return [(f'{file}:{i}', line.split('\t')) for i, line in enumerate(text.split('\n'), 1) if line.strip()]

def load(file):
    """Programs `{path: (status, arenas)}` and cases `{(path, body, arena, class): (verdict, findings)}` of one version, complete or an error."""
    programs, cases, places, end = {}, {}, set(), None
    records = rows(file); need(records, f'{file}: empty')
    for at, row in records:
        need(end is None, f'{at}: a line after END')
        if row[0] == 'END':
            need(len(row) == 3, f'{at}: END wants 2 fields')
            end = (number(row[1], at), number(row[2], at)); continue
        need(row[0] in ('PROGRAM', 'CASE'), f'{at}: unknown record {row[0]!r}')
        need(len(row) > 1 and row[1].endswith('.bork') and not row[1].startswith('/') and '..' not in row[1].split('/') and '/' in row[1], f'{at}: not a path in the repository')
        if row[0] == 'PROGRAM':
            need(len(row) == 4 and row[2] in STATUS, f'{at}: a PROGRAM wants a path, a status and a number')
            need(row[1] not in programs, f'{at}: {row[1]} is there twice')
            programs[row[1]] = (row[2], number(row[3], at))
            need((programs[row[1]][1] > 0) == (row[2] == 'arenas'), f'{at}: {row[2]} with {row[3]} arenas')
        else:
            need(len(row) >= 6 and all(row) and row[5] in VERDICTS, f'{at}: a CASE wants a path, body, arena, class, a verdict and findings')
            need((row[5] == 'refused') == (len(row) > 6), f'{at}: {row[5]} with {len(row)-6} findings')
            need(tuple(row[1:4]) not in places, f'{at}: {" ".join(row[1:4])} is there twice')
            places.add(tuple(row[1:4])); cases[tuple(row[1:5])] = (row[5], row[6:])
    need(end is not None, f'{file}: no END, it was cut off')
    need(end == (len(programs), len(cases)), f'{file}: END says {end[0]} programs and {end[1]} cases, there are {len(programs)} and {len(cases)}')
    edited, whole = collections.Counter(k[0] for k in cases if k[2] != 'unedited'), {k[0] for k in cases if k[2] == 'unedited'}
    need(set(edited) <= set(programs) and whole <= set(programs), f'{file}: cases of programs that are not there: {sorted((set(edited) | whole) - set(programs))[:3]}')
    for path, (status, arenas) in programs.items():
        need(edited[path] == arenas, f'{file}: {path} has {arenas} arenas and {edited[path]} cases')
        need((path in whole) == (status in ('no-arena', 'arenas')), f'{file}: {path} is {status}, and its unedited case is {"there" if path in whole else "missing"}')
    need(any(k[2] != 'unedited' for k in cases), f'{file}: no arena was edited')
    return programs, cases

def load_expected(file):
    out = {}
    for at, row in rows(file):
        if row[0].startswith('#'): continue
        need(len(row) == 6 and all(x.strip() for x in row), f'{at}: wants path, body, arena, class, `old -> new`, reason')
        need(row[4] in ('accepted -> refused', 'refused -> accepted'), f'{at}: unknown change {row[4]!r}')
        need(tuple(row[:4]) not in out, f'{at}: there twice')
        out[tuple(row[:4])] = (row[4], row[5])
    return out

def main(args):
    if len(args) != 3: print(__doc__, file=sys.stderr); return 2
    try: (old_programs, old), (new_programs, new), expected = load(args[0]), load(args[1]), load_expected(args[2])
    except Bad as e: print(f'FAIL: {e}', file=sys.stderr); return 1
    bad = [f'only in one version: {" ".join(k)}' for k in sorted(old.keys() ^ new.keys())]
    bad += [f'{p}: {old_programs.get(p)} and {new_programs.get(p)}' for p in sorted(old_programs.keys() | new_programs.keys()) if old_programs.get(p) != new_programs.get(p)]
    if not bad:
        count = collections.Counter(s for s, _ in new_programs.values())
        print(f'{len(new_programs)} programs: ' + ', '.join(f'{count[s]} {what}' for s, what in STATUS.items()))
        for what, whole in (('programs as they are', True), ('edited arenas', False)):
            n = collections.Counter((old[k][0], new[k][0]) for k in new if (k[2] == 'unedited') == whole)
            print(f'{sum(n.values())} {what}: ' + ', '.join(f'{n[a, b]} {a} -> {b}' for a in VERDICTS for b in VERDICTS))
    changed = {k: f'{old[k][0]} -> {new[k][0]}' for k in sorted(old.keys() & new.keys()) if old[k][0] != new[k][0]}
    for k, change in changed.items():
        why = expected.get(k, (None, ''))
        print('\n' + ' '.join(k) + f': {change}\n  because: ' + (why[1] if why[0] == change else 'NOT EXPECTED'))
        for version, cases in (('BASE', old), ('NEW', new)):
            # What this version says without the edit is no answer to the edit.
            before = [] if k[2] == 'unedited' else next(c[1] for p, c in cases.items() if p[0] == k[0] and p[2] == 'unedited')
            for finding in cases[k][1]:
                if finding not in before: print(f'  {version}: {finding}')
            if before: print(f'  {version} refuses the program without the edit too: {len(before)} findings, {len([f for f in before if f not in cases[k][1]])} of them not after the edit')
        if why[0] != change: bad.append(f'not expected: {" ".join(k)}: {change}')
    bad += [f'expected, and did not happen: {" ".join(k)}: {change}' for k, (change, _) in sorted(expected.items()) if changed.get(k) != change and k not in changed]
    print(f'\n{len(changed)} differences, {len(bad)} problems')
    for b in bad: print(f'FAIL: {b}', file=sys.stderr)
    return 1 if bad else 0

if __name__ == '__main__': sys.exit(main(sys.argv[1:]))
