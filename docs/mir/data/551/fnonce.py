"""fnonce.py BASE NEW : who may call a closure that a field holds, and how often. Kinds of the field x ways to write the call x what is done with it. NEW may accept a call of an `FnOnce` field only where
BASE accepts it, and never by its bare name; where both accept, the program ends the same, but for a closure that calls an `FnMut` field, which sees its captures and not copies of them.
Repo root, under scripts/guarded.sh. Exit 1 if not so."""
import concurrent.futures as cf, itertools, os, subprocess, sys, tempfile
sys.dont_write_bytecode = True; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from verdict import verdict
HEAD = '''class Node { id: i32 }
fun take(n: Ref<Node>): i32 { return if val x = n { x.id } else { 0 } }
fun fn2<F: Fn() -> i32>(h: F): i32 { return h() * 10 + h() }
fun mut2<F: FnMut() -> i32>(h: F): i32 {
    val a = h()
    return a * 10 + h()
}
fun once<F: FnOnce() -> i32>(h: F): i32 { return h() }
fun plain(h: () -> i32): i32 { return h() }
fun plainMut(h: FnMut() -> i32): i32 { return h() }
fun plainOnce(h: FnOnce() -> i32): i32 { return h() }
'''
# `@` is the call, `w` a variable. One call can be right for an `FnOnce`; `many` runs it more than once.
USES = {
    'direct': ('return @', 1), 'direct twice': ('return @ * 10 + @', 2), 'in a loop': ('var i = 0\n        while (i < 2) {\n            w = w * 10 + @\n            i = i + 1\n        }\n        return w', 2),
    'Fn bound': ('return fn2({ -> @ })', 2), 'FnMut bound': ('return mut2({ -> @ })', 2), 'FnOnce bound': ('return once({ -> @ })', 1),
    '() -> i32': ('return plain({ -> @ })', 1), 'FnMut() -> i32': ('return plainMut({ -> @ })', 1), 'FnOnce() -> i32': ('return plainOnce({ -> @ })', 1),
    'by name twice': ('val c = { -> @ }\n        return c() * 10 + c()', 2), 'by name, Fn bound': ('val c = { -> @ }\n        return fn2({ -> c() })', 2),
    'by name, FnMut bound': ('val c = { -> @ }\n        return mut2({ -> c() })', 2), 'by name, FnOnce bound': ('val c = { -> @ }\n        return once({ -> c() })', 1),
    'nested': ('return mut2({ -> once({ -> @ }) })', 2), 'beside a write': ('val r = once({ ->\n            w = w + 5\n            @\n        })\n        return w * 10 + r', 1),
    'by name, beside a write': ('val c = { -> @ }\n        val r = once({ ->\n            w = w + 5\n            c()\n        })\n        return w * 10 + r', 1),
    'copy or variable': ('val c = { -> @ + w }\n        w = 3\n        return c()', 1),
}
# The closure in the field uses itself up, or only could.
HOLDS = {'reads': '{ -> 6 }', 'moves out': 'move { -> take(move n) }'}
KINDS, FORMS = ('() -> i32', 'FnMut() -> i32', 'FnOnce() -> i32'), {'bare': 'o()', 'this.': 'this.o()', 'object': 'k.o()'}

def programs():
    for kind, (form, call), (use, (body, times)), (held, closure) in itertools.product(KINDS, FORMS.items(), USES.items(), HOLDS.items()):
        text = body.replace('@', call); inside = form != 'object'
        go = f'    fun go(): i32 {{\n        var w = 0\n        {text}\n    }}\n' if inside else ''
        main = f'    return k.go()\n' if inside else f'    var w = 0\n        {text}\n'
        yield (kind, form, use, held, times), HEAD+f'class K {{\n    o: {kind}\n{go}}}\nfun main(): i32 {{\n    val n: Ref<Node> = Node(6)\n    val k = K({closure})\n{main}}}\n'

def outcome(compiler, text):
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
        with open(t+'/p.bork', 'w') as f: f.write(text)
        b = subprocess.run([compiler, 'build', '-o', t+'/p', t+'/p.bork'], capture_output=True, text=True, timeout=60); v = verdict(b.returncode, b.stderr)
        return (v, b.stderr.replace(t, '')) if v != 'accepted' else (v, subprocess.run([t+'/p'], capture_output=True, timeout=30).returncode)

if __name__ == '__main__':
    every = list(programs()); wrong, count = [], {}
    with cf.ThreadPoolExecutor(8) as ex: got = list(ex.map(lambda p: [outcome(c, p[1]) for c in sys.argv[1:3]], every))
    print('field\twritten\tuse\tclosure\tBASE\tNEW')
    for ((kind, form, use, held, times), _), (base, new) in zip(every, got):
        shown = [f'exit {what}' if v == 'accepted' else v for v, what in (base, new)]; print(kind, form, use, held, *shown, sep='\t')
        ok = {'accepted', 'refused'} >= {base[0], new[0]}
        if kind.startswith('FnOnce'):
            ok &= new[0] == 'refused' or form != 'bare' and base == new
            # A closure around the call is one that runs once, for everybody who asks for its kind.
            ok &= not (new[0] == 'accepted' and use in ('Fn bound', 'FnMut bound', '() -> i32', 'FnMut() -> i32', 'by name, Fn bound', 'by name, FnMut bound', 'nested'))
        elif base[0] == new[0] == 'accepted': ok &= base == new or kind.startswith('FnMut') and use == 'copy or variable'
        elif form != 'bare': ok &= base[0] == 'accepted' and kind.startswith('FnMut') or base[0] == new[0]
        if not ok: wrong.append((kind, form, use, held, *shown))
        key = (kind.split('(')[0] or 'Fn', 'runs once' if times == 1 else 'runs more than once'); a = count.setdefault(key, [0, 0, 0]); a[0] += 1; a[1] += base[0] == 'accepted'; a[2] += new[0] == 'accepted'
    for (kind, times), (n, b, w) in count.items(): print(f'# {kind} field, {times}: {n} programs, BASE accepts {b}, NEW {w}')
    for w in wrong: print('FAIL', *w, sep=' | ')
    print(f'# {len(every)} programs, {len(wrong)} FAIL'); sys.exit(1 if wrong else 0)
