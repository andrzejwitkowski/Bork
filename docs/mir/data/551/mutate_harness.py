"""python3 docs/mir/data/551/mutate_harness.py : verdict.py, search.py and compare.py with one check taken out at a time. test_search.py has to fail for each; the tests that do are named. Two seconds
each, no compiler. Exit 1 if one is not caught."""
import concurrent.futures as cf, os, re, shutil, subprocess, sys, tempfile
HERE = os.path.dirname(os.path.abspath(__file__))
V, S, C, O = 'verdict.py', 'search.py', 'compare.py', 'fnonce.py'
MUTATIONS = [
    ('an internal error with exit 1 is a refusal', V, "    if ICE.search(said): return 'ice'\n", ''),
    ('any end but 0 is a refusal', V, "    return 'refused' if code == 1 and DIAGNOSTIC.search(said) else 'silent'", "    return 'refused'"),
    ('a refusal needs no diagnostic', V, 'code == 1 and DIAGNOSTIC.search(said)', 'code == 1'),
    ('a signal is a refusal', V, "if code < 0: return 'crash'", "if code < 0: return 'refused'"),
    ('any internal error with both names is a known one', S, 'if what in known:', "if new[0][0] == new[1][0] == 'ice': return 'KNOWN_ICE_557', ''\n    if what in known:"),
    ('as many internal errors as are listed are fine', S, "    lines += ['FAIL: '+w for w in wrong]", "    ices = [r for r in rows if r[1] == 'KNOWN_ICE_557' or r[2].startswith('ice with')]; others = [r for r in rows if r[1] == 'FAIL' and not r[2].startswith(('ice with', 'listed'))]\n    if 0 < len(ices) <= len(known) and not others and not wrong: return lines, 0\n    lines += ['FAIL: '+w for w in wrong]"),
    ('a listed program may stop with any internal error', S, "v == 'ice' and ERROR_557.search(said) for", "v == 'ice' for"),
    ('a listed program may do anything', S, "if same else ('FAIL', 'listed for #557, but it ends in another way: '+' / '.join(v for v, _ in outcomes))", "if same else ('KNOWN_ICE_557', '')"),
    ('BASE is not asked about a listed program', S, "for v, said in outcomes[known[what] == 'refused':])", 'for v, said in new)'),
    ('BASE with the taken name of a listed program may do anything', S, "in outcomes[known[what] == 'refused':]) and base[0][0] == known[what]", 'in outcomes[1:])'),
    ('an internal error with exit 0 is a program', V, "    if ICE.search(said): return 'ice'\n    if code == 0: return 'accepted'\n", "    if code == 0: return 'accepted'\n    if ICE.search(said): return 'ice'\n"),
    ('an expected fix may end in any way', C, "if ended(state, said) == 'refused' else", 'if True else'),
    ('a MIR without the call is fine', S, "    return bool(go) and 'call_closure ' in go[0]", '    return True'),
    ('the call may be in any function', S, "'call_closure ' in go[0]", "'call_closure ' in mir"),
    ('another result with another name is fine', S, 'if new[0] != new[1]:', 'if False:'),
    ('another result than BASE is fine', S, 'if new[1] != base[1]:', 'if False:'),
    ('a fix is not told from no change', S, 'if base[0] != base[1]:', 'if False:'),
    ('a time out is a refusal', S, "return 'blocked', ''", "return 'refused', ''"),
    ('what did not run is not counted', S, "decided+count['KNOWN_ICE_557'] != expected", "count['FAIL']"),
    ('the plan is not counted', S, 'if len(names) != expected or', 'if'),
    ('a missing row is fine', S, 'if [r[0] for r in rows] != names:', 'if False:'),
    ('the list may name what is not planned', S, 'if set(known)-set(names):', 'if False:'),
    ('FnOnce: a new way is fine', O, 'if accepted == (False, True):', 'if False:'),
    ('FnOnce: a mistake that is not listed is fine', O, "if (accepted == (True, True) and contract != 'once') != (name in known):", "if (accepted == (True, True) and contract != 'once') < (name in known):"),
    ('FnOnce: a listed mistake that is gone may stay in the list', O, "if (accepted == (True, True) and contract != 'once') != (name in known):", "if (accepted == (True, True) and contract != 'once') > (name in known):"),
    ('FnOnce: a listed mistake is right', O, "('RIGHT', '') if contract == 'once' else ('KNOWN_555', f'exit {new[1]}')", "('RIGHT', '')"),
    ('FnOnce: a right program may be lost', O, "('LOST' if contract == 'once' else 'REFUSED_NOW')", "'REFUSED_NOW'"),
    ('FnOnce: another result is fine', O, 'if accepted == (True, True) and base != new:', 'if False:'),
    ('FnOnce: an Fn may be refused as well', O, "('FAIL', f'an `Fn` or an `FnMut` is", "('OTHER_KIND', f'an `Fn` or an `FnMut` is"),
    ('an internal error with exit 1 is a refusal of fnonce.py', O, "        return (v, b.stderr.replace(t, '')) if v != 'accepted' else", "        if v == 'ice' and b.returncode == 1: v = 'refused'\n        return (v, b.stderr.replace(t, '')) if v != 'accepted' else"),
    ('an internal error of BASE is fine for every program', O, "if name in dies and base[0] == 'ice':", "if base[0] == 'ice':"),
    ('an internal error is no matter if the verdict is a refusal', O, 'if ICE.search(str(new[1])):', 'if False:'),
    ('only one way to write an internal error is known', O, 'if ICE.search(str(new[1])):', "if 'internal error' in str(new[1]):"),
    ('a compiler that dies is judged by what it says', O, "if not {base[0], new[0]} <= {'accepted', 'refused'}:", 'if False:'),
    ('accepted now: with any result', O, ' and new[1] == m6[name]', ''),
    ('accepted now: for any contract', O, "accepted == (False, True) and contract == 'once' and new[1]", 'accepted == (False, True) and new[1]'),
    ('accepted now: whatever BASE had against it', O, " and all('its inferred type is an `FnOnce`' in e for e in errors(base[1]))", ''),
    ('accepted now: the list may change', 'accepted_m6.txt', '# Programs of', '# The programs of'),
    ('refused on purpose: for any reason', O, 'if not accepted[1] and not (said and all(wanted in e for e in said)):', 'if False:'),
    ('refused on purpose: one right error is enough', O, 'all(wanted in e for e in said)', 'any(wanted in e for e in said)'),
    ('refused on purpose: also when it is accepted', O, "return ('REFUSED_D3', '') if accepted == (True, False) else", "return ('REFUSED_D3', '') if accepted != (False, True) else"),
    ('refused on purpose: a program that is not listed', O, "('LOST' if contract == 'once' else 'REFUSED_NOW')", "('REFUSED_D3' if contract == 'once' else 'REFUSED_NOW')"),
    ('refused on purpose: the list may change', 'refused_d3.txt', '# Frozen before', '# Written before'),
    ('a time out is a refusal of fnonce.py', O, "except subprocess.TimeoutExpired: return 'timeout', ''", "except subprocess.TimeoutExpired: return 'refused', ''"),
    ('the corpus takes any equal end for a refusal', C, "!= 'refused' or source", "== 'none' or source"),
]

def one(mutation):
    what, name, old, new = mutation
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
        # Where the repository has them: fnonce.py reads the ledger beside its directory, and the routes among the tests.
        data = t+'/docs/mir/data'; os.symlink(os.path.realpath(HERE+'/../../../../tests'), t+'/tests')
        for d in ('551', '530'): shutil.copytree(f'{HERE}/../{d}', f'{data}/{d}', ignore=shutil.ignore_patterns('*.tsv', '__pycache__'))
        shutil.copy(HERE+'/../555-m3-ledger.tsv', data)
        with open(f'{data}/551/{name}') as f: text = f.read()
        if text.count(old) != 1: return f'{what}: BROKEN, {text.count(old)} places'
        with open(f'{data}/551/{name}', 'w') as f: f.write(text.replace(old, new))
        r = subprocess.run([sys.executable, data+'/551/test_search.py'], capture_output=True, text=True, timeout=120)
    # A test that stops with an exception of Python shows that the mutation is no program, not that it was caught.
    failed, broken = (re.findall(rf'^{k}: (\w+)', r.stderr, re.M) for k in ('FAIL', 'ERROR'))
    if broken or not re.search(r'^Ran [1-9]\d* tests', r.stderr, re.M): return f'{what}: BROKEN, {r.stderr[-300:]!r}'
    return f'{what}: '+('caught by '+', '.join(failed) if failed else 'NOT CAUGHT')

if __name__ == '__main__':
    if one(('nothing changed', V, 'ICE = ', 'ICE = '))[-10:] != 'NOT CAUGHT': sys.exit('FAIL without a mutation')
    with cf.ThreadPoolExecutor(6) as ex: out = list(ex.map(one, MUTATIONS))
    bad = sum(': caught by ' not in x for x in out); print('\n'.join(out)); print(f'{len(out)-bad} of {len(out)} caught'); sys.exit(1 if bad else 0)
