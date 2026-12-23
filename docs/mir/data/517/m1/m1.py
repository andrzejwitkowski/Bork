"""m1.py build | measure OUT PROGS IDS RUNS : large programs with many loops, `none` against `align` as built by `bork build` itself. Definitions and tools: ../m0 (GATES.md, m0.py), M = its work dir.
loopsT = 600 functions with 3 loops each (one nested pair, one single) that run T times per entry and call each other at random."""
import os, random, sys, subprocess
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '../m0')); import m0
from m0 import M, sh, each

def loops(trip, rep, n=600):
    r = random.Random(517); out = []
    for i in range(n):
        k = [r.randrange(3, 60000) for _ in range(4)]; a, b = r.randrange(n), r.randrange(n)
        out.append(f'''fun g{i}(a: &rw [i32; 64], x: i32, d: i32): i32 {{
    if (d < 1) {{
        return x
    }}
    var s = x
    var i = 0
    while (i < {trip}) {{
        val y = s * {k[0]} + {k[1]}
        s = y - (y / 30011) * 30011
        a[i] = s
        i = i + 1
    }}
    var p = 0
    while (p < 2) {{
        var j = 1
        while (j < {trip}) {{
            if (a[j] > a[j - 1]) {{
                val t = a[j]
                a[j] = a[j - 1]
                a[j - 1] = t + {k[2] % 7}
            }}
            j = j + 1
        }}
        p = p + 1
    }}
    if (a[{r.randrange(trip)}] < {r.randrange(9000, 21000)}) {{
        return g{a}(&rw a, s, d - 1)
    }}
    return g{b}(&rw a, s, d - 1)
}}
''')
    zeros = ', '.join(['0'] * 64)
    return ''.join(out) + f'''fun main(): i32 {{
    var a: [i32; 64] = [{zeros}]
    var r = 0
    var s = 1
    while (r < {rep}) {{
        s = g0(&rw a, s + r - (r / 100) * 100, 200)
        r = r + 1
    }}
    println(s)
    return 0
}}
'''
PROGS = {'loops4': loops(4, 3000), 'loops16': loops(16, 1100), 'loops64': loops(64, 425)}

def build():
    for n, text in PROGS.items(): (M/f'o/{n}.bork').write_text(text)
    def one(a):
        n, v, name = a
        sh(['target/release/bork', 'build', f'--layout={v}', '--layout-strict', M/f'o/{n}.bork', '-o', M/f'o/{n}.exe-{v}'], KEEP=str(M/f'o/{n}.{name}.o'), PATH=f'{M}/shim:{os.environ["PATH"]}')
    each(one, [(n, v, name) for n in PROGS for v, name in (('none', 'base'), ('align', 'align'))])
    for n in PROGS:
        for name in ('base', 'align'):
            d = subprocess.run([m0.LL/'llvm-objdump', '-d', '--no-show-raw-insn', M/f'o/{n}.{name}.o'], capture_output=True, text=True, env=m0.ENV).stdout.splitlines()
            code = [(int(l.split(':')[0], 16), l.split(':', 1)[1].split()) for l in d if ':' in l and l.startswith(' ')]
            pad = sum(b[0]-a[0] for a, b in zip(code, code[1:]) if a[1][0].startswith('nop') or a[1][:1] == ['int3'])
            back = {int(w[1], 16) for at, w in code if w[0].startswith('j') and len(w) > 1 and w[1].startswith('0x') and int(w[1], 16) <= at}
            print(f'{n} {name}: .text {code[-1][0]+1} bytes, padding {pad}, loop starts {len(back)}, of them at a multiple of 64: {sum(x % 64 == 0 for x in back)}')
if __name__ == '__main__':
    if sys.argv[1] == 'build': build()
    else: m0.measure(sys.argv[2], 'pad', [f'{p}/off' for p in sys.argv[3].split(',')], ['A', 'A:align'], [int(x) for x in sys.argv[4].split(',')], int(sys.argv[5]))
