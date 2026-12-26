"""fnonce.py BASE NEW OUT.tsv : does NEW let an `FnOnce` run more than once where BASE did not? Every way a name or a field comes to hold one (a parameter, a bound, an alias, a field through `this`, bare,
of an object, of an object in an object, behind a reference, a type found late, ..) x every use of it (twice, in a loop, in a closure, in a closure behind a name, handed on, wrapped in an object, ..).
What a use does to the contract is written beside it:
  once     it runs at most once, and is handed on only as an `FnOnce`
  promise  it runs once here, but is handed on as something that may be called again
  many     it runs more than once
  RIGHT          once, and both accept it with the same result
  KNOWN_555      many or promise, and both accept it: a program of known_555.txt, a mistake of BASE that is still there. This is no pass
  REFUSED_NOW    many or promise, BASE accepts it and NEW refuses it
  REFUSED        both refuse it
  REFUSED_D3     once, BASE accepts it, and NEW refuses it on purpose: a program of refused_d3.txt, with the error that is written there and no other (#555, D-M4-1)
  ACCEPTED_M6    once, BASE refuses it because the type of what is called is inferred, and NEW runs it with the result of accepted_m6.txt (#555, M6)
  LOST           once, BASE accepts it and NEW refuses it: a right program is lost. FAIL
  FAIL           NEW accepts what BASE refuses (a new way), another result, a compiler that dies, KNOWN_555 that is not in the list, or a program of the list that is something else. So is a
                 program of refused_d3.txt that is accepted, and one of the ledger for M4 or of refused_d3.txt that is refused for any other reason than TAKE. BASE is fae8edf: both lists are about it
Besides these there are the routes of tests/fixtures/fnonce_fields: other ways to take an `FnOnce` out of an object, an enum or an optional, each twice. Then the same uses with an `Fn` and an `FnMut` in a field, which no rule about `FnOnce` may touch, but where they are put into an `FnOnce` field. Repo root, under scripts/guarded.sh. Exit 1 if there is a LOST or a FAIL."""
import collections, concurrent.futures as cf, itertools, os, subprocess, sys, tempfile
sys.dont_write_bytecode = True; HERE = os.path.dirname(os.path.abspath(__file__)); sys.path.insert(0, HERE)
from verdict import ICE, verdict
ROUTES, LEDGER = HERE+'/../../../../tests/fixtures/fnonce_fields', HERE+'/../555-m3-ledger.tsv'
# How the rule of M4 starts its error (`TAKE` in src/hir/resolve.rs).
TAKE = 'cannot take an `FnOnce` out of '
HEAD = '''class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun fn2<F: Fn() -> i32>(h: F): i32 { return h() * 10 + h() }
fun mut2<F: FnMut() -> i32>(h: F): i32 {
    val a = h()
    return a * 10 + h()
}
fun once<F: FnOnce() -> i32>(h: F): i32 { return h() }
__ONCE2__fun plain(h: () -> i32): i32 { return h() }
fun plainMut(h: FnMut() -> i32): i32 { return h() }
fun plainOnce(h: FnOnce() -> i32): i32 { return h() }
__PLAIN_ONCE2__fun use(h: (FnOnce() -> i32) -> i32): i32 { return h({ -> 6 }) }
class K {
    o: KIND() -> i32
    GO
}
class H { k: K }
class G<T> { o: T }
class W { w: FnOnce() -> i32 }
class M { m: FnMut() -> i32 }
class P { p: () -> i32 }
class Cell<T> { value: T }
fun make(): K {
    val n: Ref<Node> = Node(6)
    return K(HELD)
}
'''
OUT, READS = 'move { -> take(move n) }', '{ -> 6 }'
# What stands before the use, the callable, and the body it stands in.
FIELDS = {
    'field, this.': ('', 'this.o', 'method'), 'field, bare': ('', 'o', 'method'), 'field of a local': ('val k = make()', 'k.o', 'main'), 'field of a field': ('val h = H(make())', 'h.k.o', 'main'),
    'field behind an ArenaRef': ('val k0: ArenaRef<K> = make()', 'k.o', 'ref'), 'field behind a Ref': ('val k0: Ref<K> = make()', 'k.o', 'ref'),
}
SOURCES = {
    'parameter': ('', 'f', 'parameter'), 'parameter with a bound': ('', 'f', 'bound'), 'alias of a parameter': ('val g = f', 'g', 'parameter'), 'annotated local': (f'val n: Ref<Node> = Node(6)\n    val f: FnOnce() -> i32 = {OUT}', 'f', 'main'),
    **FIELDS, 'generic field': ('val f: FnOnce() -> i32 = { -> 6 }\n    val k = G(move f)', 'k.o', 'main'),
    'alias of a field, this.': ('val g = this.o', 'g', 'method'), 'alias of a field, bare': ('val g = o', 'g', 'method'), 'annotated alias of a field': ('val g: FnOnce() -> i32 = o', 'g', 'method'),
    'alias of a field of a local': ('val k = make()\n    val g = k.o', 'g', 'main'), 'type found late': ('if (false) { return plainOnce(p) }', 'p', 'closure'), 'type found late, annotated alias': ('val g: FnOnce() -> i32 = p', 'g', 'closure'),
    'type found late, alias': ('val g: FnOnce() -> i32 = p\n    val h = g', 'h', 'closure'),
}
LOOP = 'var i = 0\n    var s = 0\n    while (i < 2) {\n        s = s * 10 + @()\n        i = i + 1\n    }\n    return s'
USES = {
    'once': ('return @()', 'once'), 'either branch': ('return if (true) { @() } else { @() }', 'once'), 'closure, FnOnce bound': ('return once({ -> @() })', 'once'), 'closure, FnOnce parameter': ('return plainOnce({ -> @() })', 'once'),
    'closure by name, once': ('val c = { -> @() }\n    return c()', 'once'), 'closure by name, FnOnce bound': ('val c = { -> @() }\n    return once({ -> c() })', 'once'), 'handed on': ('return plainOnce(@)', 'once'),
    'beside a write': ('var w = 0\n    val r = once({ ->\n        w = w + 5\n        @()\n    })\n    return w * 10 + r', 'once'),
    'closure, Fn parameter': ('return plain({ -> @() })', 'promise'), 'closure, FnMut parameter': ('return plainMut({ -> @() })', 'promise'),
    'twice': ('return @() * 10 + @()', 'many'), 'loop': (LOOP, 'many'), 'branch, then again': ('val a = if (true) { @() } else { 0 }\n    return a * 10 + @()', 'many'),
    'closure, FnMut bound': ('return mut2({ -> @() })', 'many'), 'closure, Fn bound': ('return fn2({ -> @() })', 'many'), 'closure in a closure, FnMut bound': ('return mut2({ -> once({ -> @() }) })', 'many'),
    'closure by name, twice': ('val c = { -> @() }\n    return c() * 10 + c()', 'many'), 'alias of the closure, twice': ('val c = { -> @() }\n    val d = c\n    return d() * 10 + d()', 'many'),
    'move closure by name, twice': ('val c = move { -> @() }\n    return c() * 10 + c()', 'many'), 'behind a name, FnMut bound': ('val c = { -> @() }\n    return mut2({ -> c() })', 'many'),
    'behind two names, FnMut bound': ('val c = { -> @() }\n    val d = { -> c() }\n    return mut2({ -> d() })', 'many'), 'handed on, called twice': ('return plainOnce2(@)', 'many'), 'handed on to a bound, called twice': ('return once2(@)', 'many'),
    'closure handed on, called twice': ('return plainOnce2({ -> @() })', 'many'), 'closure handed on to a bound, called twice': ('return once2({ -> @() })', 'many'),
    'in an FnOnce field, twice': ('val w = W(move { -> @() })\n    return w.w() * 10 + w.w()', 'many'), 'in an FnMut field, twice': ('val w = M(move { -> @() })\n    return w.m() * 10 + w.m()', 'many'),
    'in an Fn field, twice': ('val w = P(move { -> @() })\n    return w.p() * 10 + w.p()', 'many'),
}

def program(source, use, kind='FnOnce', held=OUT):
    before, call, where = source; body = use[0].replace('@', call); text = (before+'\n    ' if before else '')+body
    # The last expression is the result of a block.
    def tail(text): head, _, last = text.rpartition('return '); return head+last
    go, node = '', '    val n: Ref<Node> = Node(6)\n'
    if where == 'main': main = f'fun main(): i32 {{\n    {text}\n}}\n'
    elif where == 'parameter': main = f'fun go(f: FnOnce() -> i32): i32 {{\n    {text}\n}}\nfun main(): i32 {{\n{node}    return go({OUT})\n}}\n'
    elif where == 'bound': main = f'fun go<F: FnOnce() -> i32>(f: F): i32 {{\n    {text}\n}}\nfun main(): i32 {{\n{node}    return go({OUT})\n}}\n'
    elif where == 'method': go = f'fun go(): i32 {{\n    {text}\n    }}\n'; main = 'fun main(): i32 {\n    val k = make()\n    return k.go()\n}\n'
    elif where == 'ref': main = f'fun main(): i32 {{\n    {before}\n    return if val k = k0 {{\n    {tail(body)}\n    }} else {{ 0 }}\n}}\n'
    elif where == 'closure': main = f'fun main(): i32 {{\n    val c0 = Cell({{ p ->\n    {tail(text)}\n    }})\n    return use(c0.value)\n}}\n'
    once2 = 'fun once2<F: FnOnce() -> i32>(h: F): i32 { return h() * 10 + h() }\n' if 'once2(' in body else ''
    plain_once2 = 'fun plainOnce2(h: FnOnce() -> i32): i32 { return h() * 10 + h() }\n' if 'plainOnce2(' in body else ''
    return HEAD.replace('__PLAIN_ONCE2__', plain_once2).replace('__ONCE2__', once2).replace('KIND() ->', '() ->' if kind == 'Fn' else kind+'() ->').replace('    GO\n', '    '+go).replace('HELD', held)+main

def programs():
    """`(name, contract, text)`; for the fields of another kind the contract is None."""
    for (s, source), (u, use) in itertools.product(SOURCES.items(), USES.items()): yield f'{s} | {u}', use[1], program(source, use)
    for kind, (s, source), (u, use) in itertools.product(('Fn', 'FnMut'), FIELDS.items(), USES.items()): yield f'{kind} {s} | {u}', None, program(source, use, kind, READS)
    for file in sorted(os.listdir(ROUTES)):
        if file.startswith('w'):
            with open(f'{ROUTES}/{file}') as f: yield f'{file[:-5]} | route', 'many', f.read()

def outcome(compiler, text, timeout=60):
    try: return ended(compiler, text, timeout)
    except subprocess.TimeoutExpired: return 'timeout', ''

def ended(compiler, text, timeout):
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
        with open(t+'/p.bork', 'w') as f: f.write(text)
        b = subprocess.run([compiler, 'build', '-o', t+'/p', t+'/p.bork'], capture_output=True, text=True, timeout=timeout); v = verdict(b.returncode, b.stderr)
        return (v, b.stderr.replace(t, '')) if v != 'accepted' else (v, subprocess.run([t+'/p'], capture_output=True, timeout=timeout).returncode)

def errors(said): return [l.split('error: ', 1)[1] for l in said.splitlines() if 'error: ' in l]

def judge(name, contract, base, new, known, takes=(), d3=(), dies=(), m6=()):
    # The programs for which BASE is known to die. It refuses them in that way, and is compared as such. For NEW, and for any other program, an internal error is no refusal.
    if name in dies and base[0] == 'ice': base = 'refused', base[1]
    if not {base[0], new[0]} <= {'accepted', 'refused'}: return 'FAIL', f'a compiler dies: {base[0]}, {new[0]}'
    if ICE.search(str(new[1])): return 'FAIL', 'an internal error, under whatever verdict'
    accepted = base[0] == 'accepted', new[0] == 'accepted'
    if accepted == (True, True) and base != new: return 'FAIL', f'another result: {base[1]}, {new[1]}'
    if name in takes or name in d3:
        said, wanted = errors(new[1]) if not accepted[1] else [], d3[name] if name in d3 else TAKE
        if not accepted[1] and not (said and all(wanted in e for e in said)): return 'FAIL', f'refused for another reason than {wanted!r}: {said[:1]}'
        if name in d3: return ('REFUSED_D3', '') if accepted == (True, False) else ('FAIL', 'in refused_d3.txt, but '+('NEW accepts it' if accepted[1] else 'BASE refuses it'))
    if contract is None:
        # An `Fn` that is put into the `FnOnce` field of `W` is an `FnOnce` there. Nothing else about an `Fn` or an `FnMut` may change.
        said = errors(new[1]) if accepted == (True, False) and name.endswith('| in an FnOnce field, twice') else []
        if said and all(TAKE+'field `w`' in e for e in said): return 'REFUSED_NOW', ''
        return ('RIGHT', '') if all(accepted) else ('REFUSED', '') if not any(accepted) else ('FAIL', f'an `Fn` or an `FnMut` is treated in another way: {base[0]}, {new[0]}')
    if name in m6:
        right = accepted == (False, True) and contract == 'once' and new[1] == m6[name] and all('its inferred type is an `FnOnce`' in e for e in errors(base[1]))
        return ('ACCEPTED_M6', '') if right else ('FAIL', f'in accepted_m6.txt, but {base[0]}, {new[0]}: {new[1]}')
    if accepted == (False, True): return 'FAIL', 'a new way: BASE refuses it'
    if (accepted == (True, True) and contract != 'once') != (name in known): return 'FAIL', 'not in known_555.txt' if name not in known else 'in known_555.txt, but it is something else now: take it out'
    if accepted == (True, True): return ('RIGHT', '') if contract == 'once' else ('KNOWN_555', f'exit {new[1]}')
    if accepted == (True, False): return ('LOST' if contract == 'once' else 'REFUSED_NOW'), new[1].strip().split('error: ')[-1][:120]
    return 'REFUSED', ''

def listed():
    with open(HERE+'/known_555.txt') as f: return {l for l in f.read().splitlines() if l and not l.startswith('#')}

def refused_d3():
    """The programs that are refused on purpose, with how their error starts."""
    with open(HERE+'/refused_d3.txt') as f: return {n: e for n, _, e in (l.split('\t') for l in f.read().splitlines() if not l.startswith('#'))}

def accepted_m6():
    """The programs that may be accepted though BASE refuses them, with their exit code."""
    with open(HERE+'/accepted_m6.txt') as f: return {n: int(e) for n, e in (l.split('\t') for l in f.read().splitlines() if not l.startswith('#'))}

def ledger():
    """The programs of the ledger that M4 has to refuse, with the test that takes the place of each."""
    with open(LEDGER) as f: return {f'{r[1]} | {r[2]}': r[8] for r in (l.split('\t') for l in f.read().splitlines()[1:]) if r[7] == 'M4'}

def dies_in_base():
    """The programs of the ledger at which the build of BASE stops with an internal error."""
    with open(LEDGER) as f: return {f'{r[1]} | {r[2]}' for r in (l.split('\t') for l in f.read().splitlines()[1:]) if r[3] == 'ICE_in_build'}

if __name__ == '__main__':
    every, known, takes, d3, dies, m6 = list(programs()), listed(), ledger(), refused_d3(), dies_in_base(), accepted_m6()
    with cf.ThreadPoolExecutor(8) as ex: got = list(ex.map(lambda p: [outcome(c, p[2]) for c in sys.argv[1:3]], every))
    rows = [(name, contract or '-', *judge(name, contract, *g, known, takes, d3, dies, m6)) for (name, contract, _), g in zip(every, got)]
    with open(sys.argv[3], 'w') as o: o.write('program\tcontract\tstatus\twhy\n'); o.writelines('\t'.join(r)+'\n' for r in rows)
    count = collections.Counter((r[1], r[2]) for r in rows); fail = [r for r in rows if r[2] in ('FAIL', 'LOST')]
    for r in fail[:60]: print(*r, sep=' | ')
    unknown = (known | set(takes) | set(d3) | set(m6))-{r[0] for r in rows}
    if unknown: print(f'FAIL: {len(unknown)} programs of known_555.txt, refused_d3.txt, accepted_m6.txt or the ledger are not planned')
    for contract in ('once', 'promise', 'many', '-'): print(f'{contract:8}', ', '.join(f'{n} {s}' for (c, s), n in sorted(count.items()) if c == contract))
    print(f'{len(every)} programs, {len(fail)} FAIL or LOST, {len(known)} known mistakes of #555, which are no pass'); sys.exit(1 if fail or unknown else 0)
