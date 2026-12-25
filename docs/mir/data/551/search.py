"""search.py COMPILER : a local value named like a function, a class or a builtin must give what the same program with another name gives.
Signatures of the global x types of the local's parameter x ways to pass the argument x a later use."""
import concurrent.futures as cf, itertools, os, re, subprocess, sys, tempfile, collections
TY = {'i32': '7', 'String': '"abc"', 'Node': 'Node(3)', 'ArenaRef<Node>': 'Node(3)', 'Ref<Node>': 'Node(3)', 'Vec<i32>': 'Vec::<i32>()', '[i32; 2]': '[1, 2]'}
USE = {'i32': 'x', 'String': 'x.length', 'Node': 'x.id', 'ArenaRef<Node>': 'idA(x)', 'Ref<Node>': 'idR(x)', 'Vec<i32>': 'x.len()', '[i32; 2]': 'x[0]'}
HEAD = '''class Node { id: i32 }
fun idA(r: ArenaRef<Node>): i32 { return if val n = r { n.id } else { 0 } }
fun idR(r: Ref<Node>): i32 { return if val n = r { n.id } else { 0 } }
'''
def programs():
    shapes = [(t, m) for t in TY for m in ('', '&', '&rw ')]
    glob = {f'fun {m}{t}': ('f', f'fun f(a: {m}{t}): i32 {{ return 100 }}\n') for t, m in shapes}
    glob.update({f'class {t}': ('P', f'class P {{ a: {t} }}\n') for t in TY})
    glob.update({b: (b, '') for b in ('print', 'strongCount', 'stringFromUtf8', 'concat')})
    glob['generic'] = ('f', 'fun f<T>(a: T): i32 { return 100 }\n')
    for (g, (name, text)), (t, m), how, later in itertools.product(glob.items(), shapes, ('', 'move ', '&', '&rw '), (0, 1)):
        yield f'{g} | ({m}{t}) | @({how}x) | {"used later" if later else "not used"}', name, HEAD+text+f'fun go(@: ({m}{t}) -> i32): i32 {{\n    var x: {t} = {TY[t]}\n    val n = @({how}x)\n    return n{" + "+USE[t] if later else ""}\n}}\nfun main(): i32 {{ return 0 }}\n'
def run(c, text, name, t):
    p = f'{t}/{os.urandom(6).hex()}.bork'; open(p, 'w').write(re.sub('@', name, text))
    r = subprocess.run([c, 'build', '--emit-mir', p], capture_output=True, text=True, timeout=60); out = r.stdout+r.stderr
    os.remove(p); return r.returncode, re.sub(rf'\b{name}\b', '@', re.sub(r"thread 'main' \(\d+\)|0x[0-9a-f]+", '', out.replace(p, 'p')))
cache = {}
c = sys.argv[1]; all = list(programs())[int(sys.argv[2]) if len(sys.argv) > 2 else 0::int(sys.argv[3]) if len(sys.argv) > 3 else 1]
with tempfile.TemporaryDirectory(dir=os.environ['TMPDIR']) as t, cf.ThreadPoolExecutor(10) as ex:
    # The global with a name of its own, and the local named like it: the same text otherwise, so the same lines and columns.
    def one(p):
        what, name, text = p; a = run(c, text, name, t); b = run(c, text, 'q'*len(name), t); return what, name, a, b
    n = collections.Counter(); shown = collections.Counter()
    for what, name, a, b in ex.map(one, all):
        kind = 'same' if a == b else f'DIFF {a[0]} fresh {b[0]}'; n[kind] += 1; n['accepted' if b[0] == 0 else 'refused'] += 1
        if a != b:
            key = (what.split(' ')[0], kind); shown[key] += 1
            if shown[key] <= 3: print(kind, '|', what, '\n    ', a[1].strip()[:200].replace('\n', ' / '), '\n    ', b[1].strip()[:200].replace('\n', ' / '))
    print(dict(n))
