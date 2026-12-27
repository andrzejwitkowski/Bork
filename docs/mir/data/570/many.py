"""many.py shapes|layouts OUT.json : programs in which a reference has more ways than are kept, for replay.rs (T19 of #570), and the 64 layouts of p6_source (T5). The corpus has next to none.
A program is NAME, SOURCE: how the ways come together, how many there are, the kind of the reference, and what is done with it."""
import itertools, json, sys
HEAD = '''class N { id: i32 }
class H { r: ArenaRef<N> }
class G { r: Ref<N> }
fun ask(r: KIND): i32 { return if val x = r { x.id } else { 0 } }
fun pass(r: KIND): KIND { return r }
'''
def ways(how, k, setting):
    if how == 'after': return ''.join(f'    if (c == {i}) {{ r = {setting(i)} }}\n' for i in range(k))
    if how == 'instead':
        s = f'r = {setting(k - 1)}'
        for i in reversed(range(k - 1)): s = f'if (c == {i}) {{ r = {setting(i)} }} else {{ {s} }}'
        return f'    {s}\n'
    # `q` takes what `r` was one round before: copies of copies, as in P6.
    return '    while (i < c) {\n' + ''.join(f'        if (i == {i}) {{ r = {setting(i)} }}\n' for i in range(k)) + '        if (i > 1) { q = r }\n        i = i + 1\n    }\n'
USE = {
    'observe': '    s = if val x = r { x.id } else { 0 }\n',
    'twice': '    if val x = r {\n        if val y = q { s = x.id + y.id }\n    }\n',
    'call': '    s = ask(r)\n',
    'passed': '    q = pass(r)\n    s = ask(q)\n',
    'copied': '    q = r\n    r = q\n    s = ask(r) + ask(q)\n',
    'field': '    val h = HOLDER(r)\n    s = if val x = h.r { x.id } else { 0 }\n',
    'stored': '    val h = HOLDER(None)\n    h.r = r\n    q = h.r\n    s = ask(q)\n',
    'closure': '    val f = { -> ask(r) }\n    s = f()\n',
    'vec': '    var v = Vec::<KIND>()\n    v.push(r)\n    s = v.len()\n',
}
def shapes():
    out = []
    for kind, how, k, made, (use, text) in itertools.product(('ArenaRef<N>', 'Ref<N>'), ('after', 'instead', 'loop'), (7, 8, 9, 12), ('named', 'new'), USE.items()):
        setting = (lambda i: f'a{i}') if made == 'named' else (lambda i: f'N({i})')
        named = ''.join(f'    val a{i}: {kind} = N({i})\n' for i in range(k)) if made == 'named' else ''
        body = f'    var c = 3\n    var i = 0\n    var s = 0\n{named}    var r: {kind} = None\n    var q: {kind} = None\n{ways(how, k, setting)}{text}    return s + i - i\n'
        source = f'{HEAD}fun main(): i32 {{\n{body}}}\n'.replace('KIND', kind).replace('HOLDER', 'H' if kind[0] == 'A' else 'G')
        out.append((f'{kind[:-3]}/{how}/{k}/{made}/{use}', source))
    return out
def p6(flips, c, inner, tail=''):
    """The body of the loop of p6_source, each of its six `if` one way or the other round. `c`: the text of a condition, `inner`: that of the inner loop."""
    two = lambda flip, k, yes, no: f'if (!({c(k)})) {{ {no} }} else {{ {yes} }}' if flip else f'if ({c(k)}) {{ {yes} }} else {{ {no} }}'
    return (two(flips[0], 1, '', two(flips[1], 2, '', 'r0 = a1') + '\n' + two(flips[2], 3, '', 'r1 = r0')) + '\n'
            + two(flips[3], 4, f'while ({inner}) {{ r0 = a2\n r1 = a3{chr(10) + tail if tail else ""} }}\n' + two(flips[4], 6, 'r1 = a4', '') + '\nr2 = r0', two(flips[5], 7, 'r0 = r1', 'r1 = a5')))
def layouts():
    arenas = '\n'.join(f'val a{i}: ArenaRef<N> = N({i})' for i in range(8)); args = ', '.join(f'c{i}: bool' for i in range(8)); out = []
    for f in itertools.product((False, True), repeat=6):
        body = p6(f, 'c{}'.format, 'c5').replace('!(c', '!c').replace(')) {', ') {')
        out.append(('p6/' + ''.join('01'[x] for x in f), f'class N {{ id: i32 }}\nfun f({args}): i32 {{\n{arenas}\nvar r0: ArenaRef<N> = None\nvar r1: ArenaRef<N> = None\nvar r2: ArenaRef<N> = None\nr0 = a0\nr1 = a6\nr2 = a7\nwhile (c0) {{\n{body}\n}}\nreturn if val x = r2 {{ x.id }} else {{ 0 }}\n}}\nfun main(): i32 {{\n    val n: ArenaRef<N> = N(0)\n    return f(false, true, true, true, true, false, true, true)\n}}\n'))
    return out
if __name__ == '__main__':
    out = {'shapes': shapes, 'layouts': layouts}[sys.argv[1]]()
    json.dump(out, open(sys.argv[2], 'w')); print(len(out), 'programs')
