"""Every way a reference made from a `Ref` can be held, written again and taken out of the block, asked of three versions.

search.py make CASES.json          writes the programs: group/source/holder/write/route
search.py table CASES.json BASE.tsv MERGED.tsv NEW.tsv     compares what search.rs printed for each version. Exit 1 if NEW is worse than it may be.

In each program `n` is an `N` that the planner puts into an arena of its own; search.rs asks about the program as it is, and with that arena made scoped. If the holder is written again with a
reference to `n` (`write` is not `none`), the edited plan breaks "a reference into a scoped arena does not leave the body" and must be refused. Groups: `arena`, the thing held is an `ArenaRef<N>`;
`adaptive`, a `Ref<N>`; `control`, an `ArenaRef<N>` that was `None` and never a `Ref`, so nothing of #530 has a part in the answer: what BASE accepts there is an older gap."""
import collections, itertools, json, sys

def programs(group):
    R, F, M = ('Ref<N>', 'strong', 'move ') if group == 'adaptive' else ('ArenaRef<N>', 'link', '')
    G = 'None' if group == 'control' else 'g.strong'
    H = (lambda v: f'H(None, {v})') if group == 'adaptive' else (lambda v: f'H({v}, None)')
    head = f'''class N {{ id: i32 }}
class H {{
    link: ArenaRef<N>
    strong: Ref<N>
}}
class W {{ h: H }}
class K {{ peer: {R} }}
class Task {{ go: () -> i32 }}
class Both {{
    held: {R}
    go: () -> i32
}}
enum Slot {{
    Empty,
    Held(node: {R}),
}}
fun seed(): H {{ return H(None, None) }}
fun narrow(r: Ref<N>): {R} {{ return r }}
fun mk(r: Ref<N>): H {{ return {H('r')} }}
fun same(w: H): H {{ return move w }}
fun idOf(a: {R}): i32 {{ return if val x = a {{ x.id }} else {{ 0 }} }}
fun run(f: () -> i32): i32 {{ return f() }}
fun use(t: &Task): i32 {{ return t.go() }}
fun useB(t: &Both): i32 {{ return t.go() }}
fun out(k: ArenaRef<K>, c: {R}) {{ if val kk = k {{ kk.peer = {M}c }} }}
fun set(w: &rw H, h: &H) {{ w.{F} = h.link }}
fun setIn(w: &W, h: &H) {{ w.h.{F} = h.link }}
fun setA(w: ArenaRef<H>, h: &H) {{ if val x = w {{ x.{F} = h.link }} }}
fun call(f: FnMut(&H) -> i32, h: &H): i32 {{ return f(&h) }}
fun keep(c: {R}): () -> i32 {{ return move (c) {{ -> if val x = c {{ x.id }} else {{ 0 }} }} }}
fun keepH(w: &H): () -> i32 {{
    val c: {R} = w.{F}
    return move (c) {{ -> if val x = c {{ x.id }} else {{ 0 }} }}
}}
fun task(w: &H): Task {{ return Task(keepH(&w)) }}
fun both(r: Ref<N>): Both {{ return Both(r, {{ -> 1 }}) }}
'''
    sources = {'conv': f'val c0: {R} = {G}', 'narrow': f'val c0 = narrow({G})'}
    if group == 'control': del sources['narrow']
    # declaration, how `v` is written into it, how it is read, its kind
    at = lambda place: lambda v: f'{place} = {v}'
    holders = {
        'var': (f'var w: {R} = {M}c0', at('w'), M+'w', 'ref'),
        'own': (f'var w = {H(M+"c0")}', at('w.'+F), 'w.'+F, 'H'),
        'mk': (f'var w = mk({G})', at('w.'+F), 'w.'+F, 'H'),
        'same': (f'var w = same(mk({G}))', at('w.'+F), 'w.'+F, 'H'),
        'nested': (f'var w = W({H(M+"c0")})', at('w.h.'+F), 'w.h.'+F, 'W'),
        'nested_mk': (f'var w = W(mk({G}))', at('w.h.'+F), 'w.h.'+F, 'W'),
        'arena': (f'val w: ArenaRef<H> = mk({G})', lambda v: f'if val x = w {{ x.{F} = {v} }}', None, 'A'),
        'both': (f'var w = both({G})', at('w.held'), 'w.held', 'Both'),
        'enum': (f'var w = Slot.Held({M}c0)', lambda v: f'w = Slot.Held({v})', None, 'enum'),
        'vec': (f'var w = Vec::<{R}>()\n        w.push({M}c0)', at('w[0]'), 'w[0]', 'vec'),
        'array': (f'var w = [{M}c0, None]', at('w[0]'), 'w[0]', 'array'),
    }
    by_callee = {'H': 'set(&rw w, &h)', 'W': 'setIn(&w, &h)', 'A': 'setA(w, &h)'}
    writes = {
        'none': lambda w, kind: '',
        'direct': lambda w, kind: w('h.link'),
        'raw': lambda w, kind: w('n'),
        'branch': lambda w, kind: f'if (h.link == n) {{ {w("h.link")} }}',
        'loop': lambda w, kind: f'var i = 0\n        while (i < 2) {{\n            {w("h.link")}\n            i = i + 1\n        }}',
        'callee': lambda w, kind: by_callee.get(kind),
        'closure': lambda w, kind: f'val e: FnMut(&H) -> i32 = {{ hh -> {w("hh.link")}\n            1 }}\n        val z = e(&h)',
        'passed': lambda w, kind: f'val z = call({{ hh -> {w("hh.link")}\n            1 }}, &h)',
    }
    def routes(read, kind):
        body = {'enum': 'when w {\n            Slot.Held(node) => { if val y = node { y.id } else { 0 } }\n            Slot.Empty => { 0 }\n        }', 'A': f'if val x = w {{ idOf(x.{F}) }} else {{ 0 }}',
                'ref': 'if val x = w { x.id } else { 0 }'}.get(kind) or f'idOf({read})'
        yield 'capture', f'val f = move (w) {{ -> {body} }}\n        val b = run(f)'
        if read:
            yield 'arg', f'out(k, {read})'
            yield 'local', f'val v: {R} = {read}\n        out(k, {M}v)'
            yield 'keep', f'val b = run(keep({read}))'
            yield 'recapture', f'val v: {R} = {read}\n        val f = move (v) {{ -> if val x = v {{ x.id }} else {{ 0 }} }}\n        val b = run(f)'
        if kind == 'H':
            yield 'keepH', 'val b = run(keepH(&w))'
            yield 'task', 'val t = task(&w)\n        val b = use(&t)'
            yield 'same', f'val v = same(move w)\n        val f = move (v) {{ -> idOf(v.{F}) }}\n        val b = run(f)'
            yield 'wrap', f'val v = W(move w)\n        val f = move (v) {{ -> idOf(v.h.{F}) }}\n        val b = run(f)'
        if kind == 'Both': yield 'useB', 'val b = useB(&w)'
        if kind == 'A': yield 'argA', f'if val x = w {{ out(k, x.{F}) }}'
    for (s, source), (o, (decl, w, read, kind)), (wn, write) in itertools.product(sources.items(), holders.items(), writes.items()):
        if 'c0' not in decl and s != 'conv' or write(w, kind) is None: continue
        for r, route in routes(read, kind):
            lines = '\n        '.join(x for x in (source if 'c0' in decl else '', decl, write(w, kind), route) if x)
            yield f'{group}/{s}/{o}/{wn}/{r}', f'''{head}fun main(): i32 {{
    val k: ArenaRef<K> = K(None)
    if (true) {{
        val g = seed()
        val n: ArenaRef<N> = N(1)
        val h = H(n, None)
        {lines}
    }}
    return 0
}}
'''

def load(file, names):
    rows = [l.rstrip('\n').split('\t') for l in open(file) if l.startswith('SEARCH\t')]
    got = {r[1]: tuple(r[2:]) for r in rows}
    if len(got) != len(rows) or set(got) != set(names) or not all(len(v) == 2 and set(v) <= {'error', 'accepts', 'refuses'} for v in got.values()): sys.exit(f'FAIL: {file} is not complete: {len(rows)} lines, {len(got)} cases of {len(names)}')
    return got

def table(cases, *files):
    names = [n for n, _ in json.load(open(cases))]; base, merged, new = (load(f, names) for f in files); bad = []
    if any(len({x[n][0] == 'error' for x in (base, merged, new)}) > 1 for n in names): sys.exit('FAIL: the front ends do not agree')
    valid = [n for n in names if new[n][0] != 'error']; written = lambda n: n.split('/')[3] != 'none'
    print(f'{len(names)} cases, {len(valid)} are programs the front end accepts')
    print('\nas they are, BASE / MERGED / NEW:'); [print(f'  {" ".join(k):28}{v}') for k, v in sorted(collections.Counter(tuple(x[n][0] for x in (base, merged, new)) for n in valid).items())]
    bad += [f'{n}: refused as it is, and BASE accepts it' for n in valid if (base[n][0], new[n][0]) == ('accepts', 'refuses')]
    bad += [f'{n}: {what} accepts it as it is, and stops with an error once it is edited' for what, x in (('BASE', base), ('MERGED', merged), ('NEW', new)) for n in valid if x[n] == ('accepts', 'error')]
    # The answer to the edit says something only if the program is accepted without it.
    asked = [n for n in valid if new[n][0] == 'accepts']
    for group in ('arena', 'adaptive', 'control'):
        for w in (True, False):
            c = collections.Counter(tuple(x[n][1] for x in (base, merged, new)) for n in asked if n.split('/')[0] == group and written(n) == w)
            print(f'\n{group}, edited, {"written again: the plan is wrong" if w else "not written: the plan is right"}, BASE / MERGED / NEW:'); [print(f'  {" ".join(k):28}{v}') for k, v in sorted(c.items())]
    older = collections.Counter()
    for n in asked:
        group, _, o, w, r = n.split('/')
        if group == 'control':
            if len({x[n][1] for x in (base, merged, new)}) > 1: bad.append(f'{n}: the versions differ where #530 has no part')
        elif written(n) and new[n][1] == 'accepts':
            if base.get(f'control/conv/{o}/{w}/{r}', ('', ''))[1] == 'accepts': older[f'{o}/{w}/{r}'] += 1
            else: bad.append(f'{n}: a wrong plan is accepted, and BASE refuses it without a Ref too')
    print('\nwrong plans NEW accepts, all of them accepted by BASE if no Ref is in it:'); [print(f'  {k} ({v})') for k, v in sorted(older.items())]
    lost = [n for n in valid if (merged[n][0], new[n][0]) == ('accepts', 'refuses')] + [n for n in asked if not written(n) and (merged[n][1], new[n][1]) == ('accepts', 'refuses')]
    print(f'\nright plans that MERGED accepts and NEW refuses, as BASE does, {len(lost)} (group/holder/route):')
    [print(f'  {k} ({v})') for k, v in sorted(collections.Counter('/'.join(n.split('/')[i] for i in (0, 2, 4)) for n in lost).items())]
    bad += [f'{n}: a right plan is refused, and BASE accepts it' for n in asked if not written(n) and base[n][1] == 'accepts' and new[n][1] == 'refuses']
    print(f'\n{len(bad)} problems'); [print(f'FAIL: {b}') for b in bad]
    return 1 if bad else 0

if sys.argv[1:2] == ['make'] and len(sys.argv) == 3: json.dump([c for g in ('arena', 'adaptive', 'control') for c in programs(g)], open(sys.argv[2], 'w'))
elif sys.argv[1:2] == ['table'] and len(sys.argv) == 6: sys.exit(table(*sys.argv[2:]))
else: sys.exit(__doc__)
