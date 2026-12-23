"""sum.py < rows : steady work per cell (1001..1002) of every variant next to the base; W as defined in GATES.md. -v: cost split."""
import re, sys
from collections import defaultdict
def fields(row, kind, at):
    out = defaultdict(int)
    for part in row.split('|'):
        if part.startswith(kind) and f'at={at} ' in part:
            for k, v in re.findall(r'(\w+)=(\d+)', part): out[k] += int(v)
    return out
def phase(row, a, b):
    d = lambda kind: (lambda x, y: defaultdict(int, {k: y[k] - x[k] for k in y}))(fields(row, kind, a) if a else defaultdict(int), fields(row, kind, b))
    w, p, m = d('bork gc work'), d('bork gc prune'), d('m0')
    an = w['members'] + w['edges'] + w['registry_entries'] + w['visited_slots']
    r = dict(me=w['members'] + w['edges'], analyses=w['analyses'], analysis=an, prune=p['checked_seeds'] + p['hint_units'] + p['scanned_units'],
             check=m['bchecks'] + m['cchecks'], issue=m['issue_units'], fail=m['fail_units'], member=m['mwrites'] + m['mfrees'], inv=m['inv_seen'])
    r['W'] = sum(r[k] for k in ('analysis', 'prune', 'check', 'issue', 'fail', 'member', 'inv')); r['m'] = m
    return r
cells = defaultdict(dict); bad = 0
for row in sys.stdin:
    g = dict(re.findall(r'(\w+)=(\S+)', row.split('|')[0]))
    if 'status' in g or g.get('exit') != '0': print('NOT OK', row.split('|')[0].strip()); bad += 1; continue
    x = fields(row, 'm0', 'exit')
    cells[(g['prog'].replace('http_', ''), int(g['n']), int(g['rep']), int(g['every']), int(g['caches']), g['policy'], g['k'] + '/' + g['work'])][g['variant']] = (phase(row, 1001, 1002), phase(row, None, 1001), (g['stdout'], x['chron'], x['chron_n']), int(g['ms']))
print(f"{'program':16}{'N':>7}{'ev':>4}{'c':>4} {'policy':9}{'K/W':>7} {'variant':8}{'analyses':>9}{'m+e':>11}{'W steady':>11}{'gain':>8}{'W build+st':>12}{'gain':>8}  issue+fail  att/ok  inv k/u/root")
for key, v in cells.items():
    base = v.get('base')
    for name, (s, b, same, ms) in v.items():
        t = lambda x: x[0]['W'] + x[1]['W']
        g = lambda f: f'{f(base) / max(f(v[name]), 1):7.1f}x' if base else '       ?'
        m = s['m']
        ok = '' if not base or same == base[2] else '  DIFFERS'
        bad += bool(ok)
        print(f"{key[0]:16}{key[1]:7}{key[3]:4}{key[4]:4} {key[5]:9}{key[6]:>7} {name:8}{s['analyses']:9}{s['me']:11}{s['W']:11}{g(lambda x: x[0]['W'])}{t(v[name]):12}{g(t)}  {s['issue'] + s['fail']:10}  {m['attempts']}/{m['issued']}  {m['inv_known']}/{m['inv_unknown']}/{m['root_miss']}{ok}")
        if '-v' in sys.argv: print('    ', {k: s[k] for k in ('analysis', 'prune', 'check', 'issue', 'fail', 'member', 'inv')}, {k: m[k] for k in ('cuts_a', 'cuts_b', 'seeds_b', 'inv_stack', 'fail_budget', 'fail_witness', 'fail_ids', 'max_attempt', 'max_analysis', 'groups_peak', 'certified', 'analyses_with_root')})
print('cells', sum(map(len, cells.values())), 'bad', bad)
if '-p' in sys.argv:  # pivot: base steady W per request, then the gain of every variant
    names = list(dict.fromkeys(n for v in cells.values() for n in v))
    print('PIVOT |program|N|every|caches|policy|K/W|base W/req|' + '|'.join(n.replace('M0_', '').replace('=1', '') for n in names if n != 'base') + '|')
    for key, v in sorted(cells.items(), key=str):
        if 'base' in v:
            b = v['base'][0]['W']
            print(f"PIVOT |{key[0]}|{key[1]}|{key[3]}|{key[4]}|{key[5]}|{key[6]}|{b / key[2]:.0f}|" + '|'.join(f"{b / max(v[n][0]['W'], 1):.1f}" if n in v else '-' for n in names if n != 'base') + '|')
