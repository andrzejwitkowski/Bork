"""#591, PR B: a reference that is the value of a block against the same code without the block.

    blocks.py BASE NEW             both compilers, `-g`, BORK_ADAPTIVE_GC=off, lease audit
    blocks.py --modes NEW          one compiler: release, and `-g` under every collector
    blocks.py --only SET ..        one of the sets (each takes a minute or less); --show PROGRAM prints one

Three sets of generated programs:
  kept    how a block gets an object that is older than it (SOURCES) x where the value goes (PLACES; for most sources two) x `if`, `when`, `if val`
  handed  how the last strong handle is handed over (LEAF) x the blocks around it (BLOCK) x where it goes (SINK), both kinds and both conversions
  elvis   the left side of `?:` x the object it is assigned to: against the left side in a `val`. A right side that runs prints `rhs`
A program is `right` if it ends like its twin: the same code without the block, for `NEW`. LIMITS are the ones that do not, by name, with the reason.
"""
import collections, concurrent.futures as cf, itertools, os, subprocess, sys, tempfile

HEAD = '''class N { id: i32 }
class K { peer: ArenaRef<N> }
class Box { k: K }
class Y { id: i32
 at: ArenaRef<N> }
class YB { y: Y }
enum E {
    P
    Q(k: K)
}
fun idOf(r: ArenaRef<N>): i32 { return if val x = r { x.id } else { 0 } }
fun clear(k: ArenaRef<K>) { if val x = k { x.peer = None } }
fun same(k: K): K { return k }
fun id<T>(x: T): T { return x }
fun mkK(): K { return K(None) }
fun pick(a: K, b: K, c: i32): K {
    if (c == 1) { return a }
    return b
}
fun orNew(k: K, c: i32): K {
    if (c == 2) { return mkK() }
    return k
}
fun orVal(k: K, c: i32): K {
    if (c == 1) { return k }
    val n = K(None)
    return n
}
fun viaVal(k: K): K {
    val r = k
    return r
}
fun viaCall(k: K): K { return same(move k) }
fun viaIf(k: K, c: i32): K { return if (c == 1) { k } else { K(None) } }
fun viaWhen(k: K, c: i32): K {
    return when (c) {
        1 => { k }
        _ => { K(None) }
    }
}
fun viaIfVal(k: K): K {
    val a: Ref<N> = N(1)
    return if val z = a { k } else { K(None) }
}
fun inLoop(k: K): K {
    var i = 0
    while (i < 3) {
        if (i == 1) { return k }
        i = i + 1
    }
    return K(None)
}
fun rec(k: K, c: i32): K {
    if (c == 0) { return k }
    return rec(move k, c - 1)
}
fun sameBox(b: Box): Box { return b }
fun sameE(e: E): E { return e }
fun opt(k: K): K? { return Some(k) }
fun wrap(k: K): K { return K(k.peer) }
fun run(f: () -> K): K { return f() }
fun after(hr: ArenaRef<K>, r: ArenaRef<N>): i32 {
    clear(hr)
    return idOf(r)
}
fun counts(r: ArenaRef<N>): i32 { return strongCount(r) * 10 + weakCount(r) }
'''
PAYLOAD = 'when (p) {\nE.Q(o) => { o.peer }\nE.P => { None }\n}'
# name: (statements before the block, statements in it, the value)
SOURCES = {
    'direct': ('', '', 'h.peer'), 'moved': ('', 'val o = move h\n', 'o.peer'), 'borrowed': ('', 'val o = &h\n', 'o.peer'),
    'call': ('', 'val o = same(move h)\n', 'o.peer'), 'call, no name': ('', '', 'same(move h).peer'), 'generic': ('', 'val o = id(move h)\n', 'o.peer'),
    'through a val': ('', 'val o = viaVal(move h)\n', 'o.peer'), 'returned call': ('', 'val o = viaCall(move h)\n', 'o.peer'), 'nested call': ('', 'val o = same(same(move h))\n', 'o.peer'),
    'first of two': ('', 'val o = pick(move h, move h2, 1)\n', 'o.peer'), 'second of two': ('', 'val o = pick(move h2, move h, 2)\n', 'o.peer'),
    'or a new one': ('', 'val o = orNew(move h, c)\n', 'o.peer'), 'or a val': ('', 'val o = orVal(move h, c)\n', 'o.peer'), 'returned if': ('', 'val o = viaIf(move h, c)\n', 'o.peer'),
    'returned when': ('', 'val o = viaWhen(move h, c)\n', 'o.peer'), 'returned if val': ('', 'val o = viaIfVal(move h)\n', 'o.peer'), 'returned in a loop': ('', 'val o = inLoop(move h)\n', 'o.peer'),
    'recursion': ('', 'val o = rec(move h, 2)\n', 'o.peer'), 'var': ('', 'var o = same(move h)\n', 'o.peer'), 'argument of the block': ('', 'val j = move h\nval o = same(move j)\n', 'o.peer'),
    'alias': ('', 'val o = same(move h)\nval p = o\n', 'p.peer'), 'borrow of a call': ('', 'val j = same(move h)\nval o = &j\n', 'o.peer'),
    'closure of the block': ('', 'val f = move (h) { -> h }\nval o = f()\n', 'o.peer'), 'closure from before': ('val f = move (h) { -> h }\n', 'val o = f()\n', 'o.peer'),
    'callback': ('', 'val f = move (h) { -> h }\nval o = run(move f)\n', 'o.peer'),
    'new holder': ('', 'val b = Box(move h)\n', 'b.k.peer'), 'new holder, call': ('', 'val b = Box(same(move h))\n', 'b.k.peer'), 'new holder, name': ('', 'val b = Box(move h)\nval o = b.k\n', 'o.peer'),
    'holder from a call': ('val bx = Box(move h)\n', 'val b = sameBox(move bx)\n', 'b.k.peer'), 'older holder': ('val b = Box(move h)\n', '', 'b.k.peer'),
    'one of two older': ('', 'val o = if (c == 1) { move h } else { move h2 }\n', 'o.peer'), 'older or new': ('', 'val o = if (c == 1) { move h } else { K(None) }\n', 'o.peer'),
    'older or new, when': ('', 'val o = when (c) {\n1 => { move h }\n_ => { K(None) }\n}\n', 'o.peer'), 'older or new, if val': ('', 'val o = if val z = a { move h } else { K(None) }\n', 'o.peer'),
    'one of two calls': ('', 'val o = if (c == 1) { same(move h) } else { same(move h2) }\n', 'o.peer'), 'call or call': ('', 'val o = if (c == 1) { same(move h) } else { mkK() }\n', 'o.peer'),
    'argument is an if': ('', 'val o = same(if (c == 1) { move h } else { move h2 })\n', 'o.peer'), 'out of an inner block': ('', 'val o = if (c == 1) {\nval i = same(move h)\nmove i\n} else { K(None) }\n', 'o.peer'),
    'payload': ('', 'val p = E.Q(move h)\n', PAYLOAD), 'payload, call': ('', 'val p = E.Q(same(move h))\n', PAYLOAD), 'payload of a call': ('val en = E.Q(move h)\n', 'val p = sameE(move en)\n', PAYLOAD),
    'older payload': ('val p = E.Q(move h)\n', '', PAYLOAD), 'nullable': ('', 'val q = opt(move h)\n', 'when (q) {\nSome(o) => { o.peer }\nNone => { None }\n}'),
    # A new object with a weak copy of the field. It does not keep the object of the field alive, and must not.
    'a copy': ('', 'val o = wrap(move h)\n', 'o.peer'),
}
MAKE = {'': 'if (true) {\nval n: ArenaRef<N> = N(7)\nh.peer = n\n}\n', 'own arena': 'h.peer = N(7)\n', 'older target': 'h.peer = n0\n'}
# name: (result, body of `g`)
PLACES = {
    'val': ('i32', 'val r: ArenaRef<N> = VAL\nclear(hr)\nreturn idOf(r)'), 'val, not cleared': ('i32', 'val r: ArenaRef<N> = VAL\nreturn idOf(r)'), 'counts': ('i32', 'val r: ArenaRef<N> = VAL\nreturn counts(r)'),
    'var': ('i32', 'var r: ArenaRef<N> = None\nr = VAL\nclear(hr)\nreturn idOf(r)'), 'argument': ('i32', 'return after(hr, VAL)'), 'return': ('ArenaRef<N>', 'return VAL'),
    'val, read, return': ('ArenaRef<N>', 'val r: ArenaRef<N> = VAL\nclear(hr)\nif (idOf(r) == 7) { return N(9) }\nreturn r'), 'older object': ('i32', 'old.at = VAL\nclear(hr)\nreturn idOf(old.at)'),
    'left of ?:': ('i32', 'val r: ArenaRef<N> = (VAL) ?: e\nclear(hr)\nreturn idOf(r)'), 'constructor': ('i32', 'val y = Y(2, VAL)\nclear(hr)\nreturn idOf(y.at)'),
    'in a loop': ('i32', 'var i = 0\nvar s = 0\nval r: ArenaRef<N> = VAL\nclear(hr)\nwhile (i < 3) {\nval q: ArenaRef<N> = if (c == 1) { r } else { e }\ns = idOf(q)\ni = i + 1\n}\nreturn s'),
}
FORMS = {'twin': '%s', 'if': 'if (c == 1) {\n%s\n} else { e }', 'when': 'when (c) {\n1 => {\n%s\n}\n_ => { e }\n}', 'if val': 'if val z = a {\n%s\n} else { e }'}


def kept():
    for (make, made), (source, (before, inside, value)), (place, (ty, body)), form in itertools.product(MAKE.items(), SOURCES.items(), PLACES.items(), FORMS):
        # Every source with two places, and some of them with every place and every way to make the object.
        if source not in ('call', 'new holder', 'older or new', 'closure of the block', 'payload') and (make or place not in ('val', 'counts')): continue
        g = body.replace('VAL', FORMS[form] % (inside + value)) if form != 'twin' else inside + body.replace('VAL', value)
        use = 'return g(move h, move h2, hr, &rw old, a, 1)' if ty == 'i32' else 'val q: ArenaRef<N> = g(move h, move h2, hr, &rw old, a, 1)\nclear(hr)\nreturn idOf(q)'
        text = HEAD + f'fun g(h: K, h2: K, hr: ArenaRef<K>, old: &rw Y, a: Ref<N>, c: i32): {ty} {{\nval e: ArenaRef<N> = None\n{before}{g}\n}}\nfun main(): i32 {{\nval a: Ref<N> = N(1)\nval n0: ArenaRef<N> = N(7)\nvar old = Y(3, None)\nval h2 = K(None)\nval h = K(None)\nval hr: ArenaRef<K> = h\n{made}{use}\n}}\n'
        for kind in ('ArenaRef', 'Ref'):
            yield f'kept|{make}|{source}|{place}|{kind}|{form}', text.replace('ArenaRef<', kind + '<')


TAKE = '''fun take(k: &rw K): F<N> {
    val r: F<N> = k.peer
    k.peer = None
    return r
}
'''
# name: (before the block, in the arm, the value, after the block)
LEAF = {
    'call': ('', '', 'take(&rw k)', ''), 'outer move': ('val t: F<N> = k.peer\nk.peer = None\n', '', 'move t', ''), 'outer copy': ('var t: F<N> = k.peer\nk.peer = None\n', '', 't', 't = None\n'),
    'outer field': ('', '', 'k.peer', 'k.peer = None\n'), 'inner val': ('', 'val t: F<N> = k.peer\nk.peer = None\n', 't', ''), 'inner call': ('', 'val t: F<N> = take(&rw k)\n', 't', ''),
    'left of ?:': ('', '', 'take(&rw k) ?: None', ''), 'right of ?:': ('val z0: F<N> = None\n', '', 'z0 ?: take(&rw k)', ''),
}
NONE = '} else { None }'
BLOCK = {
    'twin': '%s', 'if val': 'if val z = a {\n%s\n' + NONE, 'else of if val': 'if val z = e {\nNone\n} else {\n%s\n}', 'two bindings': 'if val (z = a, y = b) {\n%s\n' + NONE, 'if': 'if (c == 1) {\n%s\n' + NONE,
    'if in if val': 'if val z = a {\nif (c == 1) {\n%s\n' + NONE + '\n' + NONE, 'if val in if': 'if (c == 1) {\nif val z = a {\n%s\n' + NONE + '\n' + NONE,
    'if val in if val': 'if val z = a {\nif val y = b {\n%s\n' + NONE + '\n' + NONE, 'when in if val': 'if val z = a {\nwhen (c) {\n1 => {\n%s\n}\n_ => { None }\n}\n' + NONE,
}
SINK = {
    'return': ('G<N>', 'PREreturn VAL'), 'val, return': ('G<N>', 'PREval r: G<N> = VAL\nPOSTreturn r'), 'val': ('i32', 'PREval r: G<N> = VAL\nPOSTreturn idOf(r)'), 'var': ('i32', 'PREvar r: G<N> = None\nr = VAL\nPOSTreturn idOf(r)'),
    'argument': ('i32', 'PREreturn idOf(VAL)'), 'return in while': ('G<N>', 'while (true) {\nPREreturn VAL\n}\nreturn None'), 'return in for': ('G<N>', 'for (i in 0..3) {\nPREif (i == 1) { return VAL }\n}\nreturn None'),
}
HANDED = '''class N { id: i32 }
class K { peer: F<N> }
fun idOf(r: G<N>): i32 { return if val x = r { x.id } else { 0 } }
''' + TAKE


def handed():
    for (leaf, (pre, inn, val, post)), (sink, (ty, body)), (f, g), block in itertools.product(LEAF.items(), SINK.items(), itertools.product(('ArenaRef', 'Ref'), repeat=2), BLOCK):
        # The variable of the arm ends with it. So does that of the twin, which hands it on.
        if block == 'twin': before, value = pre + inn, 'move t' if inn else val
        else: before, value = pre, BLOCK[block] % (inn + val)
        if post and 'POST' not in body or 'for' in sink and (pre or inn): continue
        text = HANDED + f'fun g(k: &rw K, a: Ref<N>, b: Ref<N>, e: Ref<N>): {ty} {{\nval c = 1\n' + body.replace('PRE', before).replace('POST', post).replace('VAL', value) + '\n}\n'
        text += 'fun main(): i32 {\nval a: Ref<N> = N(1)\nval b: Ref<N> = N(2)\nval e: Ref<N> = None\nvar k = K(None)\nif (true) {\nval n: F<N> = N(7)\nk.peer = n\n}\nreturn ' + ('idOf(g(&rw k, a, b, e))' if ty != 'i32' else 'g(&rw k, a, b, e)') + '\n}\n'
        yield f'handed|{leaf}|{sink}|{f}-{g}|{block}', text.replace('F<', f + '<').replace('G<', g + '<')


OWN = 'val y = Y(1, None)\nval yr: Ref<Y> = y\ny.id = 2\n'
# name: (before the object the handle names, after it, the assignment)
TARGETS = {
    'an older object': (OWN, '', 'y.at = L ?: rhs(five)'), 'an object of the region': ('', 'val y = Y(1, None)\n', 'y.at = L ?: rhs(five)'), 'a younger object': ('', OWN, 'y.at = L ?: rhs(five)'),
    'a younger object, renamed': ('', OWN.replace('y', 'y0') + 'val y = move y0\n', 'y.at = L ?: rhs(five)'), 'a new object': ('', '', 'val y = Y(1, L ?: rhs(five))\nval yr: Ref<Y> = y\ny.id = 2'),
    'one from a call': ('', 'val y = dynY()\n', 'y.at = L ?: rhs(five)'), 'one from a closure': ('', 'val f = { -> dynY() }\nval y = f()\n', 'y.at = L ?: rhs(five)'), 'one in a field': ('', 'val b = YB(dynY())\n', 'b.y.at = L ?: rhs(five)'),
    'one observed': ('', OWN, 'if val q = yr { q.at = L ?: rhs(five) }'), 'a variable': ('', 'var r: ArenaRef<N> = None\n', 'r = L ?: rhs(five)'),
}
LEFT = {'the last handle': 'take(&rw k)', 'out of an if val': '(if val z = a { take(&rw k) } else { e })', 'nothing': 'e'}


def elvis():
    for (target, (first, then, assign)), (left, value), kind, form in itertools.product(TARGETS.items(), LEFT.items(), ('ArenaRef', 'Ref'), ('twin', '?:')):
        named = f'val l0: ArenaRef<N> = {value}\n' if form == 'twin' else ''
        text = HEAD + TAKE.replace('F<', 'ArenaRef<') + 'fun rhs(r: ArenaRef<N>): ArenaRef<N> {\n    println("rhs")\n    return r\n}\nfun dynY(): Y {\n    ' + OWN.replace('\n', '\n    ').rstrip() + '\n    return y\n}\n'
        text += f'fun main(): i32 {{\nval a: Ref<N> = N(1)\nval e: ArenaRef<N> = None\nval five: ArenaRef<N> = N(5)\nvar k = K(None)\n{first}if (true) {{\nval n: ArenaRef<N> = N(7)\nk.peer = n\n}}\n{then}{named}{assign.replace("L", "l0" if form == "twin" else value)}\nreturn 7\n}}\n'
        yield f'elvis|{target}|{left}|{kind}|{form}', text.replace('ArenaRef<', kind + '<')


# Not known to be younger: the left side is made for it, is `Weak` there, and the object ends before the question. The same on `main` and before PR A.
LIMITS = {f'elvis|{t}|{l}|ArenaRef|?:': 'the order of the arenas is not known' for t in ('one from a call', 'one from a closure', 'one in a field', 'one observed') for l in ('the last handle', 'out of an if val')}
CLEAN = {k: v for k, v in os.environ.items() if not k.startswith('BORK_') or k in ('BORK_RUNTIME_LIB', 'BORK_RUNTIME_DEBUG_LIB')}
MODES = [('release', None)] + [('debug', gc) for gc in ('off', 'tracing', 'rc', 'rc-hybrid')]
MUST_BE_0 = ('self_lease_attempts', 'scoped_escape_attempts', 'ledger_mismatch', 'unmatched_release', 'live_mismatch', 'invariant_aborts', 'outstanding', 'unowned_handles')


def run(binary, gc):
    env = dict(CLEAN, **({'BORK_LEASE_AUDIT': '1', 'BORK_ADAPTIVE_GC': gc} if gc else {}))
    r = subprocess.run([binary], capture_output=True, text=True, timeout=20, env=env)
    if 'invalid handle access' in r.stderr: return 'use after free'
    said = r.stdout.replace('\n', ' ')
    if r.returncode < 0 or r.returncode == 134: return f'abort {r.stderr.splitlines()[:1]}'
    if gc:
        audits = [dict(x.split('=', 1) for x in l.split()[1:]) for l in r.stderr.splitlines() if l.startswith('BORK_LEASE_AUDIT ordered_leases=')]
        if len(audits) != 1 or any(audits[0].get(k) != '0' for k in MUST_BE_0): return f'audit {[(k, a.get(k)) for a in audits for k in MUST_BE_0 if a.get(k) != "0"]}'
    return f'{said}{r.returncode}'


def outcome(compiler, text, modes):
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
        open(t + '/p.bork', 'w').write(text)
        seen = set()
        for debug in sorted({m[0] for m in modes}):
            built = subprocess.run([compiler, 'build', *(['-g'] if debug == 'debug' else []), '-o', f'{t}/{debug}', t + '/p.bork'], capture_output=True, text=True, timeout=60, env=CLEAN)
            if built.returncode: return 'verifier' if 'invalid MIR' in built.stderr else 'compiler' if 'panicked' in built.stderr or 'internal' in built.stderr else 'refused'
            seen |= {run(f'{t}/{debug}', gc) for d, gc in modes if d == debug}
        return seen.pop() if len(seen) == 1 else f'differs by mode {sorted(seen)}'


def main():
    every = list(itertools.chain(kept(), handed(), elvis()))
    if sys.argv[1] == '--only': every = [e for e in every if e[0].startswith(sys.argv[2])]; del sys.argv[1:3]
    if sys.argv[1] == '--show': print(dict(every)[sys.argv[2]]); return 0
    modes = MODES if sys.argv[1] == '--modes' else [('debug', 'off')]
    compilers = sys.argv[2:] if sys.argv[1] == '--modes' else sys.argv[1:]
    with cf.ThreadPoolExecutor(10) as ex: got = [dict(zip((n for n, _ in every), ex.map(lambda e: outcome(c, e[1], modes), every))) for c in compilers]
    new, count, wrong = got[-1], collections.Counter(), []
    print('\t'.join(['program', *(['BASE'] if len(got) == 2 else []), 'NEW', 'twin']))
    for name, _ in every:
        twin = new[name.rsplit('|', 1)[0] + '|twin']
        verdict = 'right' if new[name] == twin else 'limit' if name in LIMITS else 'refused' if new[name] in ('refused', 'verifier') else 'WRONG'
        # `BASE` accepted it with another end, or refused what it takes now.
        was = got[0][name]
        if not name.endswith('|twin') and (len(got) == 2 and was != new[name] or verdict != 'right'): print(name, *([was] if len(got) == 2 else []), new[name], twin, sep='\t')
        # A twin has no block and stays as it is. But a `return` in a loop, or one that converts, was made for the region and is now made for the result.
        if name.endswith('|twin') and was != new[name] and not (name.startswith('handed|') and '|return' in name and new[name] == '7'): verdict = 'WRONG'
        if verdict == 'WRONG' or new[name] == 'compiler' or len(got) == 2 and new[name] in ('refused', 'verifier') and was not in ('refused', 'verifier'): wrong.append(name)
        if not name.endswith('|twin'): count[name.split('|')[0], verdict, *(['' if was == new[name] else 'changed'] if len(got) == 2 else [])] += 1
    for k, n in sorted(count.items()): print('#', n, *k)
    print(f'# {len(every)} programs, {len(wrong)} wrong or newly refused: {wrong[:8]}')
    return 1 if wrong else 0


if __name__ == '__main__': sys.exit(main())
