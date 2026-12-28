"""#591, PR A: the same programs with two compilers. A reference is the value of an `if` or a `when`: 32 ways to come by it (LEAF), 2 blocks, 8 places it goes to (SINK), and the
kind in the field and of the result. Every program has to end with 7 and a clean lease audit.

  programs.py write DIR            the programs, to run one by hand: bork build -g P.bork && BORK_LEASE_AUDIT=1 BORK_ADAPTIVE_GC=off ./P
  programs.py BASE NEW > programs.tsv
                                   what the two compilers make of them, and the counts. Repo root, under scripts/guarded.sh; about 90 s.
  programs.py observed ..          the same for a second set (observed.tsv): a handle read from an observed object leaves the `if val`, as it is, in a closure, an enum, an array or an
                                   object. It looks for programs that are refused and should not be: 6 reads, 7 ways out, 6 places, with and without a name, both kinds.

right               it builds, and the program ends with 7, says nothing and has a clean audit
use after free      `-g` caught an access to memory that was given back
runtime error       another abort or signal
wrong               it ends with something else, or right but with a lease left or a word on stderr
verifier            refused by the verifier of the MIR (`invalid MIR`): the compiler says it is its own fault, and builds nothing
refused             a diagnostic about the program
ice, crash, silent  the compiler panics, dies, or gives up without a word (../551/verdict.py)
timeout             the compiler (60 s) or the program (10 s)

Exit 1 if NEW is not `right` where BASE was, or reads freed memory in a program that is not of #578 (KNOWN_578)."""
import collections, concurrent.futures as cf, itertools, os, re, subprocess, sys, tempfile
sys.dont_write_bytecode = True; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__))+'/../551')
from verdict import verdict

HEAD = '''class Node { id: i32
 me: F<Node> }
class Box { n: Node }
class BB { b: Box }
enum E {
    P
    Q(n: Node)
}
fun same(n: Node): Node { return n }
fun mk(): F<Node> {
    val o = Node(7, None)
    val h: F<Node> = o
    o.me = h
    return h
}
fun inner(b: Box): Node { return b.n }
fun idOf(r: R<Node>): i32 { return if val x = r { x.id } else { 0 } }
fun churn(k: i32): i32 {
    val a: F<Node> = Node(k, None)
    val b: F<Node> = Node(k, a)
    return if val x = b { x.id } else { 0 }
}
fun spin() {
    var i = 0
    while (i < 50) {
        churn(i + 100)
        i = i + 1
    }
}
'''
OWN="val o = same(Node(7, None))\nval h: F<Node> = o\no.me = h\n"
LEAF={
 "field": OWN+"o.me",
 "safe": OWN+"h?.me",
 "safe2": OWN+"h?.me?.me",
 "safe_field": OWN+"o.me?.me",
 "named": OWN+"val t = o.me\nt",
 "named_ty": OWN+"val t: R<Node> = o.me\nt",
 "named_var": OWN+"var t: R<Node> = o.me\nt",
 "handle": OWN+"h",
 "elvis": OWN+"o.me ?: None",
 "elvis_named": OWN+"val t = o.me\nt ?: o.me",
 "elvis_safe": OWN+"h?.me ?: o.me",
 "array": OWN+"val a = [o.me, h]\na[0]",
 "array_lit": OWN+"[o.me, h][0]",
 "inner": "val o = Box(same(Node(7, None)))\nval h: F<Node> = o.n\no.n.me = h\no.n.me",
 "inner_same": "val b = Box(Node(7, None))\nval h: F<Node> = b.n\nb.n.me = h\nb.n.me",
 "borrow": OWN+"val q = &o\nq.me",
 "payload": OWN+"val e = E.Q(o)\nwhen (e) {\n E.Q(p) => { p.me }\n E.P => { None }\n}",
 "taken": "val m = mk()\nif val x = m { x.me } else { None }",
 "lit": "val o = Node(7, None)\nval h: F<Node> = o\no.me = h\no.me",
 "lit_temp": "val t = Node(3, mk())\nval u = t.id\nNode(u, mk()).me",
 "call_inner": "val b = Box(same(Node(7, None)))\nval o = inner(b)\nval h: F<Node> = o\no.me = h\no.me",
 "inner_named": "val b = Box(same(Node(7, None)))\nval o = b.n\nval h: F<Node> = o\no.me = h\no.me",
 "inner_ref": "val b = Box(same(Node(7, None)))\nval q = &b\nval o = q.n\nval h: F<Node> = b.n\nb.n.me = h\no.me",
 "payload_call": "val e = E.Q(same(Node(7, mk())))\nwhen (e) {\n E.Q(p) => {\n p.me }\n E.P => { None }\n}",
 "payload_lit": "val e = E.Q(Node(7, mk()))\nwhen (e) {\n E.Q(p) => {\n p.me }\n E.P => { None }\n}",
 "nullable": "val o: Node? = Some(same(Node(7, mk())))\nif val p = o { p.me } else { None }",
 "deep": "val b = BB(Box(same(Node(7, None))))\nval h: F<Node> = b.b.n\nb.b.n.me = h\nb.b.n.me",
 "outer": "val t = Node(3, None)\nt.id = 4\nz.n.me",
 "outer_set": "z.n = same(Node(7, None))\nval h: F<Node> = z.n\nz.n.me = h\nz.n.me",
 "outer_set_lit": "z.n = Node(7, None)\nval h: F<Node> = z.n\nz.n.me = h\nz.n.me",
 "object": "val o = Node(7, None)\no",
 "object_moved": "val o = same(Node(7, None))\no",
}
BLOCK={"if": "if (c == 1) {\n%s\n} else { None }", "when": "when (c) {\n1 => {\n%s\n}\n_ => { None }\n}"}
SINK={
 "val": "fun main(): i32 {\nval c = 1\nval r: R<Node> = %s\nspin()\nreturn idOf(r)\n}\n",
 "var": "fun main(): i32 {\nval c = 1\nvar r: R<Node> = None\nr = %s\nspin()\nreturn idOf(r)\n}\n",
 "ret": "fun f(c: i32): R<Node> {\nreturn %s\n}\nfun main(): i32 {\nval r = f(1)\nspin()\nreturn idOf(r)\n}\n",
 "arg": "fun g(r: R<Node>): i32 {\nspin()\nreturn idOf(r)\n}\nfun main(): i32 {\nval c = 1\nreturn g(%s)\n}\n",
 "store": "class K { peer: R<Node> }\nfun main(): i32 {\nval c = 1\nval k = K(None)\nk.peer = %s\nspin()\nreturn idOf(k.peer)\n}\n",
 "ctor": "class K { peer: R<Node> }\nfun main(): i32 {\nval c = 1\nval k = K(%s)\nspin()\nreturn idOf(k.peer)\n}\n",
 "clos": "fun main(): i32 {\nval c = 1\nval f = { ->\nval r: R<Node> = %s\nspin()\nidOf(r)\n}\nreturn f()\n}\n",
 "loop": "fun main(): i32 {\nval c = 1\nvar r: R<Node> = None\nvar i = 0\nwhile (i < 3) {\nr = %s\ni = i + 1\n}\nspin()\nreturn idOf(r)\n}\n",
}
# An object from before the block, for the leaves that start with `outer`.
Z = "val z = Box(Node(7, None))\nval zh: F<Node> = z.n\nz.n.me = zh\n"
KINDS = [('ArenaRef', 'ArenaRef'), ('Ref', 'Ref'), ('ArenaRef', 'Ref'), ('Ref', 'ArenaRef')]
# With two kinds the conversion makes the handle; those go to four of the eight places.
MIXED = ('val', 'store', 'arg', 'loop')
# An object of the block is put into a field of one from before it, and the field outlives the object: #578, with or without a reference.
KNOWN_578 = 'outer_set-'

def cases():
    for (l, leaf), (b, block), (s, sink), (f, r) in itertools.product(LEAF.items(), BLOCK.items(), SINK.items(), KINDS):
        if f != r and s not in MIXED: continue
        if l.startswith('outer'): sink = sink.replace('val c = 1\n', 'val c = 1\n'+Z).replace('fun f(c: i32): R<Node> {\n', 'fun f(c: i32): R<Node> {\n'+Z)
        yield f'{l}-{b}-{s}-{f[0]}{r[0]}', (HEAD+sink % (block % leaf)).replace('F<', f+'<').replace(' R<', ' '+r+'<').replace('(r: R<', '(r: '+r+'<')

OBSERVED_HEAD = '''class Node { id: i32
 me: F<Node> }
class K { peer: F<Node>
 f: () -> i32 }
class Hold { t: F<Node>
 a: [F<Node>; 1]
 e: E
 n: Node }
enum E {
    P
    R(r: F<Node>)
}
fun mk(): F<Node> {
    val o = Node(7, None)
    val h: F<Node> = o
    o.me = h
    return h
}
fun hold(): F<Hold> { return Hold(mk(), [mk()], E.R(mk()), Node(7, mk())) }
fun idOf(r: F<Node>): i32 { return if val x = r { x.id } else { 0 } }
fun ofE(e: E): i32 { return when (e) { E.R(r) => { idOf(r) }
 E.P => { 0 } } }
fun same(r: F<Node>): F<Node> { return r }
fun call(f: () -> i32): i32 { return f() }
'''
READ={"field":"x.t","array":"x.a[0]","deep":"x.n.me","safe":"x.t?.me","elvis":"x.t ?: x.n.me","viacall":"same(x.t)"}
# how the handle leaves the arm: (type and start of the outer variable, what is put there, how it is used after)
# how the handle leaves the arm: (type and start of the outer variable, what is put there, how it is used after)
OUT={
 "ref":("F<Node>","None","%s","idOf(o)"),
 "clos":("() -> i32","{ -> 0 }","move { -> idOf(%s) }","o()"),
 "clos2":("() -> i32","{ -> 0 }","move { -> idOf(same(%s)) }","call(move o)"),
 "enum":("E","E.P","E.R(%s)","ofE(move o)"),
 "arr":("[F<Node>; 1]","[mk()]","[%s]","idOf(o[0])"),
 "obj":("F<Node>","None","Node(7, %s)","if val y = o { idOf(y.me) } else { 0 }"),
 "int":("i32","0","idOf(%s)","o"),
}
HOW={
 "value":"fun main(): i32 {\nval m = hold()\nval o: T = if val x = m {\nBODY\nVAL\n} else { START }\nreturn USE\n}\n",
 "assign":"fun main(): i32 {\nval m = hold()\nvar o: T = START\nif val x = m {\nBODY\no = VAL\n}\nreturn USE\n}\n",
 "cleared":"fun main(): i32 {\nvar m = hold()\nvar o: T = START\nif val x = m {\nm = None\nBODY\no = VAL\n}\nreturn USE\n}\n",
 "ret":"fun f(m: F<Hold>): T {\nif val x = m {\nBODY\nreturn VAL\n}\nreturn START\n}\nfun main(): i32 {\nval o = f(hold())\nreturn USE\n}\n",
 "loop":"fun main(): i32 {\nval m = hold()\nvar o: T = START\nvar i = 0\nwhile (i < 3) {\nif val x = m {\nBODY\no = VAL\n}\ni = i + 1\n}\nreturn USE\n}\n",
 "if":"fun main(): i32 {\nval m = hold()\nvar o: T = START\nif val x = m {\nBODY\no = if (x.n.id == 7) { VAL } else { START }\n}\nreturn USE\n}\n",
}
NAMED={"direct":("","%s"),"named":("val t: F<Node> = %s\n","t"),"twice":("val s: F<Node> = %s\nval t = s\n","t")}

def observed():
    for (r, read), (o, (ty, start, val, use)), (h, how), (k, (decl, name)), kind in itertools.product(READ.items(), OUT.items(), HOW.items(), NAMED.items(), ('ArenaRef', 'Ref')):
        # A closure captures a name.
        if k == 'direct' and o.startswith('clos'): continue
        body, v = (x % read if '%s' in x else x for x in (decl, name))
        text = OBSERVED_HEAD+how.replace('BODY\n', body).replace('VAL', val % v).replace('START', start).replace('USE', use).replace(': T', ': '+ty)
        yield f'{r}-{o}-{h}-{k}-{kind[0]}', text.replace('F<', kind+'<')

CLEAN = {k: v for k, v in os.environ.items() if not k.startswith('BORK_') or k.endswith('_LIB')}
AUDIT = {**CLEAN, 'BORK_LEASE_AUDIT': '1', 'BORK_ADAPTIVE_GC': 'off'}

def outcome(compiler, case):
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
        open(t+'/p.bork', 'w').write(case[1])
        try: built = subprocess.run([compiler, 'build', '-g', '-o', t+'/p', t+'/p.bork'], capture_output=True, text=True, timeout=60, env=CLEAN)
        except subprocess.TimeoutExpired: return 'timeout: compiler'
        end = verdict(built.returncode, built.stderr)
        if end != 'accepted':
            # What the verifier found, without the numbers that change with every edit.
            found = re.search(r'invalid MIR for `[^`]*`: (?:bb\d+(?:\[\d+\])?: )?(.*)', built.stderr)
            if end == 'ice' and found and built.returncode == 1 and 'panicked' not in built.stderr: return 'verifier: '+re.sub(r'\d+', 'N', found[1])
            return f'{end}: '+re.sub(r'^\S*?p\.bork:?', '', built.stderr.strip().split('\n')[0])[:150]
        try: r = subprocess.run([t+'/p'], capture_output=True, text=True, timeout=10, env=AUDIT)
        except subprocess.TimeoutExpired: return 'timeout: program'
        if 'invalid handle access' in r.stderr: return 'use after free'
        audit = [dict(x.split('=', 1) for x in l.split()[1:]) for l in r.stderr.splitlines() if l.startswith('BORK_LEASE_AUDIT ordered_leases=')]
        said = [l for l in r.stderr.splitlines() if not l.startswith('BORK_LEASE_AUDIT ')]
        if r.returncode < 0 or r.returncode == 134: return f'runtime error: {r.returncode} '+' '.join(said)[:100]
        if (r.returncode, r.stdout, said) != (7, '', []): return f'wrong: exit {r.returncode} {(r.stdout+" ".join(said))[:80]!r}'
        zero = ('self_lease_attempts', 'scoped_escape_attempts', 'ledger_mismatch', 'unmatched_release', 'live_mismatch', 'invariant_aborts', 'outstanding', 'unowned_handles')
        bad = {k: audit[0].get(k) for k in zero if audit[0].get(k) != '0'} if len(audit) == 1 else 'no audit'
        return f'wrong: audit {bad}' if bad else 'right'

if __name__ == '__main__':
    if sys.argv[1] == 'observed': del sys.argv[1]; cases = observed
    every = list(cases())
    if sys.argv[1] == 'write':
        for name, text in every: open(f'{sys.argv[2]}/{name}.bork', 'w').write(text)
        sys.exit()
    with cf.ThreadPoolExecutor(9) as ex: base, new = (list(ex.map(lambda c: outcome(compiler, c), every)) for compiler in sys.argv[1:3])
    print('program\tBASE\tNEW')
    for (name, _), b, n in zip(every, base, new): print(name, b, n, sep='\t')
    kind = lambda x: x.split(':')[0]
    for (b, n), k in sorted(collections.Counter(zip(map(kind, base), map(kind, new))).items(), key=lambda x: -x[1]): print(f'# {k}\t{b} -> {n}')
    bad = [name for (name, _), b, n in zip(every, base, new) if n != 'right' and (b == 'right' or kind(n) not in ('verifier', 'refused') and not name.startswith(KNOWN_578))]
    print(f'# {len(every)} programs, {len(bad)} worse or wrong: {bad[:5]}'); sys.exit(1 if bad else 0)
